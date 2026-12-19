//! A report's whole exchange through the monitor's own admission, reader,
//! custody and serving, and the child that carries it: the transport the
//! turn policy's terminal-failure contract rests on.

use super::*;
use crate::cli::monitor::fixtures::*;
use crate::cli::turn_custody::Turns;
use crate::cli::turn_wire::{Frame, Report, TurnResult, WireVerdict};
use crate::cli::watch_store::Producer;

const SESSION: &str = "session-handshake";

/// A timer event no log keeps: the monitor holds it for its author until
/// a presentation of it is delivered.
fn transient(author: &AgentLabel) -> Vec<(Stream, WaitItem)> {
    vec![(
        author.clone().into(),
        WaitItem::TimerEvent {
            presentation: None,
            name: "transient-probe".into(),
            recurrence: None,
            id: "transient-probe".into(),
            due_at: 100,
            content: "UNLOGGED-PAYLOAD".into(),
            selector: None,
        },
    )]
}

fn gathered_with(
    repo: &std::path::Path,
    author: &AgentLabel,
    state: &crate::repo_state::RepoState,
    pending: &[(Stream, WaitItem)],
) -> crate::cli::turn_custody::Gathered {
    holding(pending.to_vec()).gather(repo, Some(state), author, &mut Reading::afresh())
}

/// What the next Stop of another connection is presented.
fn presented_next(
    turns: &mut Turns,
    author: &AgentLabel,
    g: &crate::cli::turn_custody::Gathered,
) -> String {
    let next = turns.answer(author, 999, &stop_report(), true, g).unwrap();
    assert!(next.presentation().is_some(), "presented afresh: {next:?}");
    next.rendered.unwrap_or_default()
}

/// A presentation that is not delivered, because the hook's emit failed
/// or its connection closed without a result, leaves the transient work
/// it carried held and owed: the next Stop is presented it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_emit_keeps_unlogged_work_owed() {
    for ending in ["emit failed", "closed"] {
        let (repo, author, state) = owed_repo().await;
        let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut hook = Hook::carrying(repo.path(), &author, &stop_report(), ours);
        let client = admitted(theirs, repo.path(), &heard_tx).await;
        let conn = client.conn;
        let mut clients = vec![client];
        let mut turns = Turns::new(repo.path().to_path_buf());
        let mut pending = transient(&author);
        let leaving = in_sources(&mut Default::default(), &mut pending, |sources| {
            in_turns(&mut turns, |custody| {
                serve_reports(
                    repo.path(),
                    &mut clients,
                    Some(&state),
                    None,
                    &mut Reading::afresh(),
                    sources,
                    custody,
                )
            })
        });
        let (frame, mut hook) = tokio::task::spawn_blocking(move || (hook.frame(), hook))
            .await
            .unwrap();
        assert!(
            frame
                .rendered
                .as_ref()
                .unwrap()
                .contains("UNLOGGED-PAYLOAD")
        );
        match ending {
            "emit failed" => {
                hook.answer(&TurnResult::EmitFailed {
                    presentation: frame.presentation().unwrap().clone(),
                    why: "write failed".into(),
                });
                let (_, Heard::Line(line)) = next_heard(&mut heard).await else {
                    panic!("expected a result");
                };
                let settled = holding_in(&mut pending, |sources| {
                    in_turns(&mut turns, |custody| {
                        settle_result(
                            repo.path(),
                            Some(&state),
                            &author,
                            conn,
                            serde_json::from_str(&line).unwrap(),
                            sources,
                            custody,
                        )
                    })
                });
                assert!(settled.unwrap().is_none(), "nothing commits");
            }
            _ => turns.closed(
                &author,
                conn,
                &gathered_with(repo.path(), &author, &state, &pending),
            ),
        }
        drop(hook.stdin);
        hook.child.join().unwrap();
        for writer in leaving {
            let _ = writer.await;
        }
        assert_eq!(pending, transient(&author), "{ending}: still held");
        let g = gathered_with(repo.path(), &author, &state, &pending);
        assert!(
            presented_next(&mut turns, &author, &g).contains("UNLOGGED-PAYLOAD"),
            "{ending}: the failed presentation must leave transient work owed"
        );
    }
}

/// A presentation whose verdict could not even be queued to its carrier
/// fails at once: nobody can answer for it, so it is not left in flight,
/// and what it carried is presented to the next Stop.
#[tokio::test]
async fn a_presentation_its_carrier_never_received_fails_at_once() {
    let (repo, author, state) = owed_repo().await;
    let (out, queued) = tokio::sync::mpsc::channel(CLIENT_QUEUE);
    drop(queued);
    let mut clients = vec![Client {
        who: Served::Agent {
            author: author.clone(),
        },
        holder: None,
        out,
        writer: None,
        farewell: None,
        answering: Default::default(),
        shown: Default::default(),
        conn: 7,
        admitted: Default::default(),
        unavailable: false,
        report: Some(Box::new(Reporting {
            report: stop_report(),
            stepped: false,
            reader: None,
        })),
    }];
    let mut turns = Turns::new(repo.path().to_path_buf());
    let mut pending = transient(&author);
    in_sources(&mut Default::default(), &mut pending, |sources| {
        in_turns(&mut turns, |custody| {
            serve_reports(
                repo.path(),
                &mut clients,
                Some(&state),
                None,
                &mut Reading::afresh(),
                sources,
                custody,
            )
        })
    });
    assert!(clients.is_empty(), "the carrier is retired");
    assert_eq!(turns.state(&author).unwrap().outstanding, None);
    let g = gathered_with(repo.path(), &author, &state, &pending);
    assert!(presented_next(&mut turns, &author, &g).contains("UNLOGGED-PAYLOAD"));
}

/// A delivered presentation discharges the transient work it carried, and
/// only that: it is not presented again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_discharges_the_transient_work_it_presented() {
    let (repo, author, state) = owed_repo().await;
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut hook = Hook::carrying(repo.path(), &author, &stop_report(), ours);
    let client = admitted(theirs, repo.path(), &heard_tx).await;
    let conn = client.conn;
    let mut clients = vec![client];
    let mut turns = Turns::new(repo.path().to_path_buf());
    let other = AgentLabel::parse("other").unwrap();
    let mut pending = transient(&author);
    pending.extend(transient(&other));
    let leaving = in_sources(&mut Default::default(), &mut pending, |sources| {
        in_turns(&mut turns, |custody| {
            serve_reports(
                repo.path(),
                &mut clients,
                Some(&state),
                None,
                &mut Reading::afresh(),
                sources,
                custody,
            )
        })
    });
    let (frame, mut hook) = tokio::task::spawn_blocking(move || (hook.frame(), hook))
        .await
        .unwrap();
    assert!(
        frame
            .rendered
            .as_ref()
            .unwrap()
            .contains("UNLOGGED-PAYLOAD")
    );
    let arrived = (
        Stream::from(author.clone()),
        WaitItem::TimerEvent {
            presentation: None,
            name: "arrived-in-flight".into(),
            recurrence: None,
            id: "arrived-in-flight".into(),
            due_at: 200,
            content: "LATER-PAYLOAD".into(),
            selector: None,
        },
    );
    pending.push(arrived.clone());
    hook.answer(&TurnResult::Delivered {
        presentation: frame.presentation().unwrap().clone(),
    });
    let (_, Heard::Line(line)) = next_heard(&mut heard).await else {
        panic!("expected a result");
    };
    let settled = holding_in(&mut pending, |sources| {
        in_turns(&mut turns, |custody| {
            settle_result(
                repo.path(),
                Some(&state),
                &author,
                conn,
                serde_json::from_str(&line).unwrap(),
                sources,
                custody,
            )
        })
    });
    assert!(settled.unwrap().is_some(), "the delivery commits");
    let mut kept = transient(&other);
    kept.push(arrived);
    assert_eq!(pending, kept, "only what it presented is discharged");
    hook.child.join().unwrap();
    for writer in leaving {
        let _ = writer.await;
    }
    let g = gathered_with(repo.path(), &author, &state, &pending);
    let next = presented_next(&mut turns, &author, &g);
    assert!(
        !next.contains("UNLOGGED-PAYLOAD") && next.contains("LATER-PAYLOAD"),
        "{next}"
    );
}

/// An agent whose binding goes is retired from custody at the fold that
/// sees it, before its check-in is due: the nearest deadline is gone, so
/// the monitor's loop has nothing to wake for.
#[tokio::test]
async fn an_unbinding_seen_by_a_fold_retires_the_check_in_it_owed() {
    let (repo, author, state) = owed_repo().await;
    let (mut turns, due_at) = attended(repo.path(), &author, &state);
    assert_eq!(turns.next_deadline(), Some(due_at));
    crate::agent_store::release_binding(
        repo.path(),
        &author,
        &clank_core::SessionId::parse(SESSION).unwrap(),
    )
    .unwrap();
    in_turns(&mut turns, |custody| {
        custody.facts(
            repo.path(),
            &state,
            &mut Sources::hosting(Default::default()),
        )
    });
    assert_eq!(turns.next_deadline(), None);
    assert!(
        !crate::agent_store::agents_root(repo.path())
            .join("claude/turn.json")
            .exists(),
        "retired on disk too"
    );
}

/// The loop's step at a deadline with no waiter to serve presents
/// nothing, and leaves the check-in owed, shown so, and not due again: the
/// loop cannot spin on a deadline only a park can discharge.
#[tokio::test]
async fn a_deadline_with_no_waiter_owes_its_check_in_and_is_not_due_again() {
    let (repo, author, state) = owed_repo().await;
    let then = crate::cli::turn_custody::now_ms() - 120_000;
    let mut turns = Turns::new(repo.path().to_path_buf());
    attend_sleeper(
        &mut turns,
        &author,
        &gathered(repo.path(), &author, &state).at(then),
    );
    let due = turns.next_deadline().expect("armed");
    let mut clients = Vec::new();
    let mut recovery =
        crate::cli::recovery::Driver::new(repo.path().to_path_buf(), "/nonexistent".into());
    let leaving = in_clients(&mut clients, |clients| {
        in_custody(&mut turns, &mut recovery, |custody| {
            deadline_round(
                repo.path(),
                Some(&state),
                clients,
                &mut Sources::hosting(Default::default()),
                custody,
                due,
            )
        })
    })
    .1;
    assert!(leaving.is_empty());
    assert!(turns.due_authors(u64::MAX).is_empty(), "not due again");
    assert!(!turns.presenting(&author), "nothing presented");
    let g = gathered(repo.path(), &author, &state);
    let shown = turns.projection(&author, &g).attended;
    assert_eq!(shown[0].check_in.as_deref(), Some("check-in due"));
}

/// The loop's step at a due deadline leaves nothing due behind it, even
/// for an agent unbound since its check-in was armed: the next deadline
/// is never one already passed, so the loop cannot spin on it.
#[tokio::test]
async fn a_due_check_in_of_an_unbound_agent_is_not_due_again() {
    let (repo, author, state) = owed_repo().await;
    let (mut turns, due_at) = attended(repo.path(), &author, &state);
    crate::agent_store::release_binding(
        repo.path(),
        &author,
        &clank_core::SessionId::parse(SESSION).unwrap(),
    )
    .unwrap();
    due_check_ins(&mut turns, due_at, |author| {
        gathered(repo.path(), author, &state).at(due_at)
    });
    assert!(turns.next_deadline().is_none_or(|at| at > due_at));
    assert!(turns.due_authors(due_at).is_empty());
}

/// Recovery holding `author` as bound now: a Claude, resumed by typing.
fn recovering(repo: &std::path::Path, author: &AgentLabel) -> crate::cli::recovery::Driver {
    let binding = crate::agent_store::binding(repo, author).unwrap().unwrap();
    let mut recovery = crate::cli::recovery::Driver::new(repo.to_path_buf(), "/nonexistent".into());
    recovery.reconcile(
        vec![crate::cli::recovery::Facts {
            agent_dir: crate::agent_store::agents_root(repo).join(author.as_str()),
            author: author.clone(),
            session: binding.clone(),
            auto: true,
            work: vec![],
            ledger: crate::cli::ledger::Ledger::owing_if(false),
            role: "master".into(),
            blind_nudge: None,
            stall: None,
            attended: false,
            blocked_on: None,
            asking: false,
            projection: Default::default(),
        }],
        0,
    );
    recovery
}

/// Register "sleeper" as a `clank run` of this test's own process, from no
/// turn state at all: the custody, and when its check-in is due. A run, so
/// it attends across turns.
fn attended(
    repo: &std::path::Path,
    author: &AgentLabel,
    state: &crate::repo_state::RepoState,
) -> (Turns, u64) {
    let _ = std::fs::remove_file(
        crate::agent_store::agents_root(repo)
            .join(author.as_str())
            .join("turn.json"),
    );
    let mut turns = Turns::new(repo.to_path_buf());
    let g = gathered(repo, author, state);
    attend_run(&mut turns, author, "sleeper", &g);
    let due = turns.next_deadline().expect("a check-in is owed");
    (turns, due)
}

fn attend_run(
    turns: &mut Turns,
    author: &AgentLabel,
    desc: &str,
    g: &crate::cli::turn_custody::Gathered,
) {
    let pid = std::process::id() as i32;
    turns
        .attend(
            author,
            clank_core::turn_policy::AttendRequest::Run {
                session: clank_core::SessionId::parse(SESSION).unwrap(),
                proof: crate::cli::turn_custody::shell_proof(
                    pid,
                    &crate::proc_identity::token_for(pid).expect("our own token"),
                ),
                desc: desc.into(),
                expect: 60_000,
            },
            g,
        )
        .unwrap();
}

fn attend_sleeper(turns: &mut Turns, author: &AgentLabel, g: &crate::cli::turn_custody::Gathered) {
    attend_named(turns, author, "sleeper", g);
}

fn attend_named(
    turns: &mut Turns,
    author: &AgentLabel,
    name: &str,
    g: &crate::cli::turn_custody::Gathered,
) {
    turns
        .attend(
            author,
            clank_core::turn_policy::AttendRequest::Declare {
                session: clank_core::SessionId::parse(SESSION).unwrap(),
                name: name.into(),
                desc: None,
                expect: 60_000,
            },
            g,
        )
        .unwrap();
}

/// A repo whose master `claude` is bound to [`SESSION`] and owed one timer
/// event, folded.
async fn owed_repo() -> (TempRepo, AgentLabel, crate::repo_state::RepoState) {
    let (repo, author, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    (repo, author, state)
}

/// A repo whose master `claude` is bound to [`SESSION`] with a timer source
/// whose event is not logged yet.
fn timer_repo() -> (TempRepo, AgentLabel, clank_core::agent_config::TimerSource) {
    let repo = TempRepo::new();
    let author = AgentLabel::parse("claude").unwrap();
    crate::cli::agent::add_repo_roster_agent(
        repo.path(),
        &author,
        crate::cli::teams_config::AgentDescription {
            tool: clank_core::Tool::Claude,
            launch: None,
            initial_prompt: None,
        },
        crate::cli::teams_config::RosterRole::Commit,
    )
    .unwrap();
    crate::cli::agent::set_repo_master(repo.path(), &author).unwrap();
    let timer = clank_core::agent_config::TimerSource {
        interrupt: false,
        interrupt_message: None,
        name: "check".into(),
        repeat_every: None,
        due_at: "1970-01-01T00:01:40Z".into(),
        content: Some("scheduled work".into()),
    };
    crate::agent_store::update_agent_config(repo.path(), &author, |config| {
        config.wait_events = vec![clank_core::agent_config::WaitEventSource::Timer(
            timer.clone(),
        )];
    })
    .unwrap();
    crate::agent_store::bind_session_to_agent(
        repo.path(),
        &author,
        clank_core::Tool::Claude,
        &clank_core::SessionId::parse(SESSION).unwrap(),
    )
    .unwrap();
    crate::agent_store::set_auto_mode(repo.path(), &author, clank_core::AutoMode::On).unwrap();
    (repo, author, timer)
}

fn log_timer_event(repo: &std::path::Path, timer: &clank_core::agent_config::TimerSource) {
    log_timer_occurrence(repo, timer, 100, "scheduled work");
}

fn log_timer_occurrence(
    repo: &std::path::Path,
    timer: &clank_core::agent_config::TimerSource,
    due_at: u64,
    content: &str,
) {
    use crate::cli::github::log::{EventLog, Transport as Wal};
    let events = crate::agent_store::agents_root(repo).join("claude/events");
    std::fs::create_dir_all(&events).unwrap();
    let id = format!("timer/{due_at}");
    EventLog::open(&events, &timer.source_key(None))
        .unwrap()
        .append_inbox(
            Wal::Timer,
            Some(&id),
            None,
            Some(due_at),
            &WaitItem::TimerEvent {
                presentation: None,
                name: "check".into(),
                recurrence: None,
                id: id.clone(),
                due_at,
                content: content.into(),
                selector: None,
            },
        )
        .unwrap();
}

/// [`stop_report`] as a current hook reports it, with its start time.
fn hooked_stop(started: u64) -> Report {
    Report::TurnEnd {
        stop: clank_core::turn_policy::TurnEndReport {
            tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
            hook_started: Some(started),
            tool: clank_core::Tool::Claude,
            session: clank_core::SessionId::parse(SESSION).unwrap(),
            place: Default::default(),
            capped: false,
        },
        deadline: u64::MAX,
        questions: Vec::new(),
    }
}

fn stop_report() -> Report {
    Report::TurnEnd {
        stop: clank_core::turn_policy::TurnEndReport {
            tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
            hook_started: None,
            tool: clank_core::Tool::Claude,
            session: clank_core::SessionId::parse(SESSION).unwrap(),
            place: Default::default(),
            capped: false,
        },
        deadline: u64::MAX,
        questions: Vec::new(),
    }
}

/// The monitor's side of a connection: admitted by the real handshake,
/// with its reader started as the owner loop starts it.
async fn admitted(
    theirs: std::os::unix::net::UnixStream,
    repo: &std::path::Path,
    heard: &tokio::sync::mpsc::UnboundedSender<(u64, Heard)>,
) -> Client {
    theirs.set_nonblocking(true).unwrap();
    let mut client = greet(tokio::net::UnixStream::from_std(theirs).unwrap(), repo)
        .await
        .expect("admitted")
        .client();
    let reader = client
        .report
        .as_mut()
        .and_then(|r| r.reader.take())
        .expect("a report's read side");
    tokio::spawn(hear(client.conn, reader, heard.clone()));
    client
}

/// The hook's side of the child: its stdin pipe and the frames it prints.
struct Hook {
    stdin: std::io::PipeWriter,
    frames: std::io::BufReader<std::io::PipeReader>,
    child: std::thread::JoinHandle<()>,
}

/// The `clank wait --turn-end` child's own carry, on a thread of this
/// process: it reads its owner from `owner`, prints frames to `frames`, and
/// reaches the test's monitors over `ours`, one connection per attempt in
/// order, and nothing once they are spent.
pub(super) fn carrier(
    repo: &std::path::Path,
    author: &AgentLabel,
    owner: std::io::PipeReader,
    mut frames: std::io::PipeWriter,
    ours: Vec<std::os::unix::net::UnixStream>,
) -> std::thread::JoinHandle<()> {
    let (repo, author) = (repo.to_path_buf(), author.clone());
    for stream in &ours {
        stream.set_nonblocking(true).unwrap();
    }
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let streams = std::sync::Mutex::new(std::collections::VecDeque::from(ours));
                let attach = |who: Who| -> std::pin::Pin<
                    Box<dyn std::future::Future<Output = Attempt> + Send + '_>,
                > {
                    let stream = streams.lock().unwrap().pop_front();
                    let repo = repo.clone();
                    Box::pin(async move {
                        let Some(stream) = stream else {
                            return Attempt::Unproven("its monitors are spent".into());
                        };
                        settled(greet_at(
                            "test-socket",
                            &repo,
                            who,
                            std::time::Instant::now() + ATTACH_BUDGET,
                            move |_, _| stream.try_clone(),
                        ))
                        .unwrap_or_else(Attempt::Unproven)
                    })
                };
                crate::cli::turn_child::carry(
                    &repo,
                    &author,
                    Some(SESSION.into()),
                    crate::cli::turn_child::Owner::reading(owner),
                    &mut frames,
                    &attach,
                    &crate::upgrade::Authority::unwatched(),
                    crate::cli::monitor::outage::scripted::Scripted::default(),
                )
                .await;
            })
    })
}

impl Hook {
    /// Start the child carrying `report` over `ours`, the client end of a
    /// connection the test's monitor greets.
    fn carrying(
        repo: &std::path::Path,
        author: &AgentLabel,
        report: &Report,
        ours: std::os::unix::net::UnixStream,
    ) -> Self {
        Self::following(repo, author, report, vec![ours])
    }

    /// [`Hook::carrying`], over one connection per monitor the child is to
    /// find, in the order it finds them.
    fn following(
        repo: &std::path::Path,
        author: &AgentLabel,
        report: &Report,
        ours: Vec<std::os::unix::net::UnixStream>,
    ) -> Self {
        use std::io::Write;
        let (owner_read, mut stdin) = std::io::pipe().unwrap();
        let (frames_read, frames_write) = std::io::pipe().unwrap();
        writeln!(stdin, "{}", serde_json::to_string(report).unwrap()).unwrap();
        let child = carrier(repo, author, owner_read, frames_write, ours);
        Hook {
            stdin,
            frames: std::io::BufReader::new(frames_read),
            child,
        }
    }

    fn frame(&mut self) -> Frame {
        use std::io::BufRead;
        let mut line = String::new();
        self.frames.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim_end()).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    fn answer(&mut self, result: &TurnResult) {
        use std::io::Write;
        writeln!(self.stdin, "{}", serde_json::to_string(result).unwrap()).unwrap();
    }
}

async fn next_heard(
    heard: &mut tokio::sync::mpsc::UnboundedReceiver<(u64, Heard)>,
) -> (u64, Heard) {
    tokio::time::timeout(std::time::Duration::from_secs(10), heard.recv())
        .await
        .expect("the reader reports")
        .expect("the reader is alive")
}

fn serve(
    repo: &std::path::Path,
    clients: &mut Vec<Client>,
    state: &crate::repo_state::RepoState,
    turns: &mut Turns,
) -> Vec<tokio::task::JoinHandle<Wrote>> {
    in_turns(turns, |custody| {
        serve_reports(
            repo,
            clients,
            Some(state),
            None,
            &mut Reading::afresh(),
            &mut Sources::hosting(Default::default()),
            custody,
        )
    })
}

fn gathered(
    repo: &std::path::Path,
    author: &AgentLabel,
    state: &crate::repo_state::RepoState,
) -> crate::cli::turn_custody::Gathered {
    Sources::hosting(Default::default()).gather(repo, Some(state), author, &mut Reading::afresh())
}

/// The handshake, end to end: the verdict reaches the hook while the
/// child is alive and waiting; the hook's one result is forwarded on the
/// same connection that carried the presentation, ahead of its close; and
/// the monitor credits it to that connection and commits once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verdict_and_its_result_travel_on_one_connection() {
    let (repo, author, state) = owed_repo().await;
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut hook = Hook::carrying(repo.path(), &author, &stop_report(), ours);
    let client = admitted(theirs, repo.path(), &heard_tx).await;
    let conn = client.conn;
    let mut clients = vec![client];
    let mut turns = Turns::new(repo.path().to_path_buf());
    let leaving = serve(repo.path(), &mut clients, &state, &mut turns);
    assert!(
        clients.is_empty(),
        "a delivered report is retired from serving"
    );

    let frame = tokio::task::spawn_blocking(move || {
        let frame = hook.frame();
        (frame, hook)
    })
    .await
    .unwrap();
    let (frame, mut hook) = frame;
    let presentation = frame.presentation().expect("delivered").clone();
    assert!(
        frame
            .rendered
            .as_deref()
            .is_some_and(|t| t.contains("scheduled work")),
        "{frame:?}"
    );
    assert!(
        !hook.child.is_finished(),
        "the child is alive, waiting on its result"
    );
    assert_eq!(turns.carrier(conn), Some(&author));

    hook.answer(&TurnResult::Delivered {
        presentation: presentation.clone(),
    });
    let (from, said) = next_heard(&mut heard).await;
    assert_eq!(
        from, conn,
        "the result came back on the carrying connection"
    );
    let Heard::Line(line) = said else {
        panic!("the result comes before the close");
    };
    let result: TurnResult = serde_json::from_str(&line).unwrap();
    assert_eq!(result.presentation(), &presentation);
    let g = gathered(repo.path(), &author, &state);
    assert!(turns.result(&author, from, result, &g).unwrap().is_some());
    let (_, closed) = next_heard(&mut heard).await;
    assert!(matches!(closed, Heard::Closed));
    hook.child.join().unwrap();
    for writer in leaving {
        let _ = writer.await;
    }
}

/// An attending Claude agent's turn-end parks its hook's wait rather than
/// ending it silently, so an event logged afterwards still wakes it, on
/// the same parked connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attending_agents_turn_end_parks_and_a_later_event_wakes_it() {
    let (repo, author, timer) = timer_repo();
    let state = folded(repo.path()).await.unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = Sources::hosting(Default::default()).gather(
        repo.path(),
        Some(&state),
        &author,
        &mut Reading::afresh(),
    );
    attend_sleeper(&mut turns, &author, &g);
    let serve_now = |clients: &mut Vec<Client>, state, turns: &mut Turns| {
        in_turns(turns, |custody| {
            serve_reports(
                repo.path(),
                clients,
                Some(state),
                None,
                &mut Reading::afresh(),
                &mut Sources::hosting(Default::default()),
                custody,
            )
        })
    };

    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut hook = Hook::carrying(repo.path(), &author, &stop_report(), ours);
    let client = admitted(theirs, repo.path(), &heard_tx).await;
    let conn = client.conn;
    let mut clients = vec![client];
    let _ = serve_now(&mut clients, &state, &mut turns);
    let (parked, mut hook) = tokio::task::spawn_blocking(move || (hook.frame(), hook))
        .await
        .unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park);
    assert_eq!(clients.len(), 1, "the parked report is held");
    assert!(turns.next_deadline().is_some(), "the attendance qualified");

    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    let leaving = serve_now(&mut clients, &state, &mut turns);
    assert!(clients.is_empty(), "the wake retires the report");
    let (woke, mut hook) = tokio::task::spawn_blocking(move || (hook.frame(), hook))
        .await
        .unwrap();
    let presentation = woke.presentation().expect("the event is presented").clone();
    assert!(
        woke.rendered
            .as_deref()
            .is_some_and(|t| t.contains("scheduled work")),
        "{woke:?}"
    );
    hook.answer(&TurnResult::Delivered { presentation });
    let (from, _) = next_heard(&mut heard).await;
    assert_eq!(from, conn);
    hook.child.join().unwrap();
    for writer in leaving {
        let _ = writer.await;
    }
}

/// How long a step the child owes may take before the test calls it lost.
const FOLLOWED_WITHIN: std::time::Duration = std::time::Duration::from_secs(15);

/// The artist4 case. A parked agent's monitor goes away twice under it, a
/// message for it lands while it has none, and another agent's block is
/// pending throughout. The child decides nothing about any of that: it
/// follows to the monitor that replaces them, and that monitor's fold
/// presents the message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_owed_behind_anothers_block_is_delivered_by_the_monitor_replacing_two_lost() {
    let (repo, author, _timer) = timer_repo();
    crate::cli::block::asked(repo.path(), "codex", "which-way", "which way?");
    assert!(
        crate::cli::wait::blocked(repo.path(), &author),
        "the block is what a fold of the child's own would have parked on"
    );

    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs): (Vec<_>, Vec<_>) = (0..3)
        .map(|_| std::os::unix::net::UnixStream::pair().unwrap())
        .unzip();
    let mut theirs = theirs.into_iter();
    let hook = Hook::following(repo.path(), &author, &stop_report(), ours);
    let frame_of = |mut hook: Hook| async move {
        tokio::time::timeout(
            FOLLOWED_WITHIN,
            tokio::task::spawn_blocking(move || (hook.frame(), hook)),
        )
        .await
        .expect("the child prints what its monitor said")
        .unwrap()
    };
    let mut next_monitor = async || {
        tokio::time::timeout(
            FOLLOWED_WITHIN,
            admitted(theirs.next().unwrap(), repo.path(), &heard_tx),
        )
        .await
        .expect("the child follows to the next monitor")
    };

    let state = folded(repo.path()).await.unwrap();
    let mut clients = vec![next_monitor().await];
    let _ = serve(
        repo.path(),
        &mut clients,
        &state,
        &mut Turns::new(repo.path().to_path_buf()),
    );
    let (parked, hook) = frame_of(hook).await;
    assert_eq!(parked.verdict, WireVerdict::Park, "nothing is owed yet");
    clients.clear();

    drop(next_monitor().await);

    crate::inbox::deliver(
        repo.path(),
        &author,
        None,
        "2026-11-10T11:10:00Z",
        "the retakes are in",
    )
    .unwrap();
    let client = next_monitor().await;
    let conn = client.conn;
    let mut clients = vec![client];
    let state = folded(repo.path()).await.unwrap();
    let leaving = serve(
        repo.path(),
        &mut clients,
        &state,
        &mut Turns::new(repo.path().to_path_buf()),
    );
    let (woke, mut hook) = frame_of(hook).await;
    let presentation = woke
        .presentation()
        .expect("the replacement presents the message")
        .clone();
    assert!(
        woke.rendered
            .as_deref()
            .is_some_and(|t| t.contains("the retakes are in")),
        "{woke:?}"
    );
    hook.answer(&TurnResult::Delivered { presentation });
    let said = loop {
        match next_heard(&mut heard).await {
            (from, said) if from == conn => break said,
            (_, lost) => assert!(matches!(lost, Heard::Closed), "{lost:?}"),
        }
    };
    assert!(
        matches!(said, Heard::Line(_)),
        "the result comes back on the replacement's connection: {said:?}"
    );
    hook.child.join().unwrap();
    for writer in leaving {
        let _ = writer.await;
    }
}

/// Where work arriving after the park comes from.
#[derive(Clone, Copy, Debug)]
enum Later {
    /// An event appended to the agent's log.
    Logged,
    /// An emission no log keeps, held by the monitor until delivered.
    Pending,
}

/// Attendance holds recovery only over work the session received, from
/// either source of later work. Work it received stays held. Work arriving
/// after its hook parked is owed and unquieted whether or not that hook is
/// still there: a wait that has not been handed the work is not delivering
/// it, so recovery's facts, the deadline's gate and the last look before a
/// send all let recovery wake it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attendance_holds_recovery_only_over_work_the_session_received() {
    recovery_after_a_lost_park(Later::Logged).await;
    recovery_after_a_lost_park(Later::Pending).await;
}

async fn recovery_after_a_lost_park(later: Later) {
    use crate::cli::recovery::Gate;
    let (repo, author, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = Sources::hosting(Default::default()).gather(
        repo.path(),
        Some(&state),
        &author,
        &mut Reading::afresh(),
    );
    let shown = turns.answer(&author, 1, &stop_report(), true, &g).unwrap();
    let presentation = shown.presentation().expect("presented").clone();
    turns
        .result(&author, 1, TurnResult::Delivered { presentation }, &g)
        .unwrap();
    attend_run(&mut turns, &author, "sleeper", &g);
    let parked = turns.answer(&author, 2, &stop_report(), true, &g).unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park);

    type Pending = [(Stream, WaitItem)];
    let facts = |state: &crate::repo_state::RepoState, pending: &Pending, turns: &mut Turns| {
        let [facts] = in_sources(&mut Default::default(), &mut pending.to_vec(), |sources| {
            in_turns(turns, |custody| custody.facts(repo.path(), state, sources))
        })
        .facts
        .try_into()
        .unwrap();
        facts
    };
    let look = |state: &crate::repo_state::RepoState,
                pending: &Pending,
                clients: &mut Vec<Client>,
                turns: &mut Turns| {
        let (reply, _) = tokio::sync::oneshot::channel();
        let ask = Authorize {
            author: author.clone(),
            attempt: crate::cli::recovery::AttemptRef {
                session: SESSION.into(),
                opened_by: "t1".into(),
                n: 1,
            },
            screen: None,
            transport: crate::cli::recovery::Transport::Typed,
            state: Some(state.clone()),
            reply,
        };
        let mut sources = holding(pending.to_vec());
        let (last, _) = in_clients(clients, |clients| {
            last_look(repo.path(), clients, &sources, turns, &ask).map(|(look, _)| Gate::of(look))
        });
        let (due, _) = in_clients(clients, |clients| {
            due_gate(
                repo.path(),
                clients,
                turns,
                Some(state),
                &mut sources,
                &author,
                SESSION,
            )
        });
        assert_eq!(
            last,
            Some(due),
            "{later:?}: the last look agrees with the deadline's gate"
        );
        last
    };
    let held = facts(&state, &[], &mut turns);
    assert!(
        !held.ledger.owed().is_empty() && held.attended,
        "received work: {held:?}"
    );
    assert_eq!(
        look(&state, &[], &mut Vec::new(), &mut turns),
        Some(Gate::Hold)
    );

    let (heard_tx, _heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let hook = Hook::carrying(repo.path(), &author, &stop_report(), ours);
    let mut clients = vec![admitted(theirs, repo.path(), &heard_tx).await];
    let _ = in_turns(&mut turns, |custody| {
        serve_reports(
            repo.path(),
            &mut clients,
            Some(&state),
            None,
            &mut Reading::afresh(),
            &mut Sources::hosting(Default::default()),
            custody,
        )
    });
    let (frame, hook) = tokio::task::spawn_blocking(move || {
        let mut hook = hook;
        (hook.frame(), hook)
    })
    .await
    .unwrap();
    assert_eq!(frame.verdict, WireVerdict::Park);

    let (now, pending) = match later {
        Later::Logged => {
            log_timer_occurrence(repo.path(), &timer, 200, "later work");
            (folded(repo.path()).await.unwrap(), Vec::new())
        }
        Later::Pending => (state.clone(), transient(&author)),
    };
    let parked = facts(&now, &pending, &mut turns);
    assert!(
        !parked.ledger.owed().is_empty() && !parked.attended,
        "{later:?}: owed, and no parked hook stands in for its delivery: {parked:?}"
    );
    assert_eq!(
        look(&now, &pending, &mut clients, &mut turns),
        Some(Gate::Go)
    );

    clients.clear();
    drop(hook.stdin);
    hook.child.join().unwrap();
    let lost = facts(&now, &pending, &mut turns);
    assert!(
        !lost.ledger.owed().is_empty() && !lost.attended,
        "{later:?}: unseen work is recoverable: {lost:?}"
    );
    assert_eq!(
        look(&now, &pending, &mut Vec::new(), &mut turns),
        Some(Gate::Go)
    );
}

/// EOF on the hook's pipe before a result is a failed emit: the child
/// says so on the carrying connection, and the presentation fails
/// terminally with nothing committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pipe_closed_before_a_result_is_a_failed_emit() {
    let (repo, author, state) = owed_repo().await;
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let hook = Hook::carrying(repo.path(), &author, &stop_report(), ours);
    let client = admitted(theirs, repo.path(), &heard_tx).await;
    let conn = client.conn;
    let mut clients = vec![client];
    let mut turns = Turns::new(repo.path().to_path_buf());
    let _leaving = serve(repo.path(), &mut clients, &state, &mut turns);
    let (mut hook, frame) = tokio::task::spawn_blocking(move || {
        let mut hook = hook;
        let frame = hook.frame();
        (hook, frame)
    })
    .await
    .unwrap();
    let presentation = frame.presentation().unwrap().clone();
    let Hook { stdin, child, .. } = std::mem::replace(
        &mut hook,
        Hook {
            stdin: std::io::pipe().unwrap().1,
            frames: std::io::BufReader::new(std::io::pipe().unwrap().0),
            child: std::thread::spawn(|| {}),
        },
    );
    drop(stdin);
    let (from, said) = next_heard(&mut heard).await;
    assert_eq!(from, conn);
    let Heard::Line(line) = said else {
        panic!("an explicit failure before the close");
    };
    let result: TurnResult = serde_json::from_str(&line).unwrap();
    assert!(
        matches!(&result, TurnResult::EmitFailed { presentation: p, .. } if p == &presentation)
    );
    let g = gathered(repo.path(), &author, &state);
    assert!(turns.result(&author, from, result, &g).unwrap().is_none());
    child.join().unwrap();
}

/// A carrier that disappears — the hook and its child killed — closes its
/// connection with no result: the monitor reads that as a failed emit,
/// and commits nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_carrier_fails_its_presentation_and_commits_nothing() {
    let (repo, author, state) = owed_repo().await;
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let hello = Hello {
        proto: PROTO,
        build: None,
        repo: repo.path().to_string_lossy().to_string(),
        who: Who::Agent {
            author: author.to_string(),
            holder: Some(Holder {
                tool: clank_core::Tool::Claude,
                session: SESSION.into(),
            }),
            has_cli_sources: false,
            turn_end: Some(stop_report()),
            automatic: false,
        },
    };
    {
        use std::io::Write;
        writeln!(&ours, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
    }
    let client = admitted(theirs, repo.path(), &heard_tx).await;
    let conn = client.conn;
    let mut clients = vec![client];
    let mut turns = Turns::new(repo.path().to_path_buf());
    let _leaving = serve(repo.path(), &mut clients, &state, &mut turns);
    assert_eq!(turns.carrier(conn), Some(&author));
    drop(ours);
    let (from, said) = next_heard(&mut heard).await;
    assert_eq!((from, matches!(said, Heard::Closed)), (conn, true));
    let g = gathered(repo.path(), &author, &state);
    turns.closed(&author, from, &g);
    assert_eq!(turns.carrier(conn), None, "failed, terminally");
    let row = crate::cli::github::log::EventLog::open(
        &crate::agent_store::agents_root(repo.path()).join("claude/events"),
        &clank_core::agent_config::TimerSource {
            interrupt: false,
            interrupt_message: None,
            name: "check".into(),
            repeat_every: None,
            due_at: "1970-01-01T00:01:40Z".into(),
            content: None,
        }
        .source_key(None),
    )
    .unwrap()
    .read_rows()
    .unwrap()
    .unwrap()
    .rows
    .remove(0);
    assert!(row.woken_at.is_none(), "nothing was committed");
}

/// A result that arrives on any other connection — another report's, a
/// stale hook's — is not the carrier's and cannot settle the
/// presentation; the carrier's own still can.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_result_on_a_foreign_connection_is_never_credited() {
    let (repo, author, state) = owed_repo().await;
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let hello = |report: Report| Hello {
        proto: PROTO,
        build: None,
        repo: repo.path().to_string_lossy().to_string(),
        who: Who::Agent {
            author: author.to_string(),
            holder: Some(Holder {
                tool: clank_core::Tool::Claude,
                session: SESSION.into(),
            }),
            has_cli_sources: false,
            turn_end: Some(report),
            automatic: false,
        },
    };
    let connect = |report: Report| {
        use std::io::Write;
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        writeln!(&ours, "{}", serde_json::to_string(&hello(report)).unwrap()).unwrap();
        (ours, theirs)
    };
    let (carrier_end, theirs) = connect(stop_report());
    let carrier = admitted(theirs, repo.path(), &heard_tx).await;
    let carrier_conn = carrier.conn;
    let mut clients = vec![carrier];
    let mut turns = Turns::new(repo.path().to_path_buf());
    let _leaving = serve(repo.path(), &mut clients, &state, &mut turns);
    let presentation = {
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(carrier_end.try_clone().unwrap());
        let mut welcome = String::new();
        reader.read_line(&mut welcome).unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let Note::Verdict(frame) = serde_json::from_str(line.trim_end()).unwrap() else {
            panic!("{line}");
        };
        frame.presentation().unwrap().clone()
    };

    let (foreign_end, theirs) = connect(stop_report());
    let foreign = admitted(theirs, repo.path(), &heard_tx).await;
    let foreign_conn = foreign.conn;
    assert_ne!(foreign_conn, carrier_conn);
    {
        use std::io::Write;
        let result = TurnResult::Delivered {
            presentation: presentation.clone(),
        };
        writeln!(&foreign_end, "{}", serde_json::to_string(&result).unwrap()).unwrap();
    }
    let (from, said) = next_heard(&mut heard).await;
    assert_eq!(from, foreign_conn);
    let Heard::Line(line) = said else {
        panic!("a line");
    };
    assert_eq!(
        turns.carrier(from),
        None,
        "the foreign connection carries nothing"
    );
    let g = gathered(repo.path(), &author, &state);
    assert!(
        turns
            .result(&author, from, serde_json::from_str(&line).unwrap(), &g)
            .is_err(),
        "a result from another connection is refused"
    );
    assert_eq!(
        turns.carrier(carrier_conn),
        Some(&author),
        "still in flight"
    );
    assert!(
        turns
            .result(
                &author,
                carrier_conn,
                TurnResult::Delivered { presentation },
                &g
            )
            .unwrap()
            .is_some()
    );
}

/// The incident of 2026-11-11 at the monitor's custody: six declarations
/// fall due at different times while the agent's hook stays parked. Each
/// re-step of that park at a deadline is handed the check-in of what fell
/// due, in the check-in's own words, and the result on the carrying
/// connection spends it; the park that follows holds until the next
/// deadline, and two due at one moment share one.
#[tokio::test]
async fn attendances_falling_due_while_parked_are_checked_in_through_the_park() {
    let (repo, author, _) = timer_repo();
    let state = folded(repo.path()).await.unwrap();
    let start = crate::cli::turn_custody::now_ms() - 3_600_000;
    let at = |t: u64| gathered(repo.path(), &author, &state).at(t);
    let mut turns = Turns::new(repo.path().to_path_buf());
    for (i, offset) in [0, 10, 20, 30, 50, 50].into_iter().enumerate() {
        attend_named(
            &mut turns,
            &author,
            &format!("review {i}"),
            &at(start + offset * 1000),
        );
    }
    let mut conn = 1;
    let mut held_report = hooked_stop(start + 55_000);
    let first = turns.answer(&author, conn, &held_report, true, &at(start + 55_000));
    assert_eq!(first.unwrap().verdict, WireVerdict::Park);
    let mut shown = Vec::new();
    while let Some(due) = turns.next_deadline() {
        let held = turns.answer(&author, conn, &held_report, false, &at(due - 1));
        assert_eq!(held.unwrap().verdict, WireVerdict::Park);
        turns.fall_due(&author, &at(due));
        let frame = turns
            .answer(&author, conn, &held_report, false, &at(due))
            .unwrap();
        let presentation = frame.presentation().expect("handed to the park").clone();
        let text = frame.rendered.unwrap_or_default();
        assert!(text.starts_with("Check-in: declared work "), "{text}");
        shown.push(
            (0..6)
                .filter(|i| text.contains(&format!("\"review {i}\"")))
                .inspect(|i| {
                    assert!(
                        text.contains(&format!("clank attend 'review {i}' --expect 2m")),
                        "{text}"
                    );
                })
                .collect::<Vec<_>>(),
        );
        assert!(
            turns
                .result(
                    &author,
                    conn,
                    TurnResult::Delivered { presentation },
                    &at(due)
                )
                .unwrap()
                .is_some()
        );
        conn += 1;
        held_report = hooked_stop(due + 1);
        let next = turns.answer(&author, conn, &held_report, true, &at(due + 1));
        assert_eq!(next.unwrap().verdict, WireVerdict::Park, "once each");
    }
    assert_eq!(shown, [vec![0], vec![1], vec![2], vec![3], vec![4, 5]]);
}

/// A check-in reaches the agent only as the frame its parked hook prints,
/// and only that hook's result spends it. Until the result the row says it
/// is owed; a failed emit leaves it owed for the next park, and a delivery
/// says it was checked in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_in_reaches_the_parked_hook_and_only_its_result_spends_it() {
    for ending in ["emit failed", "delivered"] {
        let (repo, author, _) = timer_repo();
        let state = folded(repo.path()).await.unwrap();
        let then = crate::cli::turn_custody::now_ms() - 120_000;
        let mut turns = Turns::new(repo.path().to_path_buf());
        attend_sleeper(
            &mut turns,
            &author,
            &gathered(repo.path(), &author, &state).at(then),
        );
        let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut hook = Hook::carrying(repo.path(), &author, &stop_report(), ours);
        let client = admitted(theirs, repo.path(), &heard_tx).await;
        let mut clients = vec![client];
        let leaving = serve(repo.path(), &mut clients, &state, &mut turns);
        let (frame, mut hook) = tokio::task::spawn_blocking(move || (hook.frame(), hook))
            .await
            .unwrap();
        let presentation = frame.presentation().expect("a presentation").clone();
        let text = frame.rendered.clone().unwrap_or_default();
        assert!(
            text.starts_with("Check-in: declared work \"sleeper\"")
                && text.contains("clank attend sleeper --expect 2m"),
            "{ending}: {text}"
        );
        let g = gathered(repo.path(), &author, &state);
        let row = |turns: &mut Turns| turns.projection(&author, &g).attended[0].check_in.clone();
        assert_eq!(row(&mut turns).as_deref(), Some("check-in due"), "{ending}");
        hook.answer(&match ending {
            "emit failed" => TurnResult::EmitFailed {
                presentation,
                why: "write failed".into(),
            },
            _ => TurnResult::Delivered { presentation },
        });
        let (from, Heard::Line(line)) = next_heard(&mut heard).await else {
            panic!("{ending}: expected a result");
        };
        let _ = turns.result(&author, from, serde_json::from_str(&line).unwrap(), &g);
        drop(hook.stdin);
        hook.child.join().unwrap();
        for writer in leaving {
            let _ = writer.await;
        }
        match ending {
            "emit failed" => {
                assert_eq!(row(&mut turns).as_deref(), Some("check-in due"));
                let retry = presented_next(&mut turns, &author, &g);
                assert!(retry.starts_with("Check-in: declared work \"sleeper\""));
                assert!(
                    retry.contains("clank attend sleeper --expect 2m"),
                    "{retry}"
                );
            }
            _ => {
                assert_eq!(row(&mut turns).as_deref(), Some("checked in"));
                let next = turns
                    .answer(&author, 999, &stop_report(), true, &g)
                    .unwrap();
                assert_eq!(next.verdict, WireVerdict::Park, "once");
            }
        }
    }
}

/// Recovery's transport rides the monitor's connection: a turn the harness
/// reported is recorded by the monitor, which answers how a retry would
/// reach the harness, and a helper's answer is taken; either from a
/// session no longer bound is refused and records nothing.
#[tokio::test]
async fn recovery_requests_are_carried_out_for_a_bound_session_only() {
    let (repo, author, _) = owed_repo().await;
    let mut recovery =
        crate::cli::recovery::Driver::new(repo.path().to_path_buf(), "/nonexistent".into());
    let record = crate::cli::recovery::observed_path(
        &crate::agent_store::agents_root(repo.path()).join(author.as_str()),
    );
    let turn = serde_json::json!({
        "session": SESSION, "turn": "started", "id": "u1", "class": "unknown", "at": 1,
    });
    let observe = |session: &str| Control::Observe {
        author: author.to_string(),
        tool: clank_core::Tool::Claude,
        session: session.into(),
        turn: turn.clone(),
    };
    let wire: Control =
        serde_json::from_str(&serde_json::to_string(&observe(SESSION)).unwrap()).unwrap();
    assert_eq!(wire, observe(SESSION), "it travels whole");
    let (said, acts) = recovery_control(repo.path(), &mut recovery, &wire, 0).unwrap();
    assert_eq!(
        said,
        crate::cli::recovery::retry_announcement(clank_core::Tool::Claude)
    );
    assert!(acts.is_empty());
    let recorded = || std::fs::read_to_string(&record).unwrap_or_default();
    assert_eq!(recorded(), format!("{turn}\n"));
    assert_eq!(
        recovery_control(repo.path(), &mut recovery, &observe("session-gone"), 0).map(|(s, _)| s),
        Err("this session no longer holds the label".to_string())
    );
    assert_eq!(recorded(), format!("{turn}\n"), "nothing more recorded");

    let reply = |session: &str| Control::RecoveryReply {
        author: author.to_string(),
        tool: clank_core::Tool::Claude,
        reply: crate::cli::recovery::Reply {
            session: session.into(),
            opened_by: "u1".into(),
            n: 1,
            answer: crate::cli::recovery::ReplyAnswer::Submitted,
            started: None,
        },
    };
    let wire: Control =
        serde_json::from_str(&serde_json::to_string(&reply(SESSION)).unwrap()).unwrap();
    assert_eq!(wire, reply(SESSION));
    assert_eq!(
        recovery_control(repo.path(), &mut recovery, &wire, 0).map(|(s, _)| s),
        Ok("recorded".to_string())
    );
    assert_eq!(
        recovery_control(repo.path(), &mut recovery, &reply("session-gone"), 0).map(|(s, _)| s),
        Err("this session no longer holds the label".to_string())
    );
}

/// Attend and clear requests at the monitor's control seam travel whole,
/// two runs with one `--desc` are two entries told apart by their
/// processes, a declaration under a run's `--desc` renews that run, and a
/// run's rollback clears only its own entry.
#[tokio::test]
async fn attend_and_clear_requests_are_scoped_to_their_entry() {
    let (repo, author, state) = owed_repo().await;
    let mut turns = Turns::new(repo.path().to_path_buf());
    let now = || {
        Sources::hosting(Default::default()).gather(
            repo.path(),
            Some(&state),
            &author,
            &mut Reading::afresh(),
        )
    };
    let session = clank_core::SessionId::parse(SESSION).unwrap();
    let proof = |pid: i32| {
        crate::cli::turn_custody::shell_proof(
            pid,
            &crate::proc_identity::token_for(pid).expect("a live process"),
        )
    };
    let (me, parent) = (
        std::process::id() as i32,
        std::os::unix::process::parent_id() as i32,
    );
    let run = |pid: i32| Control::Run {
        author: author.to_string(),
        session: session.clone(),
        desc: "test run".into(),
        expect_ms: 600_000,
        proof: proof(pid),
    };
    let clear = |which| Control::Clear {
        author: author.to_string(),
        session: session.clone(),
        which,
    };
    let control = |turns: &mut Turns, c: &Control| {
        let wire: Control = serde_json::from_str(&serde_json::to_string(c).unwrap()).unwrap();
        assert_eq!(&wire, c, "it travels whole");
        turn_control(repo.path(), turns, &wire, |_| now()).map(|(_, said)| said)
    };
    let said = control(&mut turns, &run(me)).unwrap();
    assert!(said.contains("until its process ends"), "{said}");
    assert!(control(&mut turns, &run(parent)).is_ok());
    let entries = |turns: &Turns| turns.state(&author).unwrap().attendances.len();
    assert_eq!(entries(&turns), 2, "one entry per registered process");
    let said = control(
        &mut turns,
        &Control::Attend {
            author: author.to_string(),
            session: session.clone(),
            name: "test run".into(),
            desc: None,
            expect_ms: 1_200_000,
        },
    )
    .unwrap();
    assert!(said.starts_with("renewed"), "{said}");
    assert_eq!(entries(&turns), 2, "the runs were renewed, nothing added");
    attend_named(&mut turns, &author, "sleeper", &now());
    assert_eq!(entries(&turns), 3);

    assert_eq!(
        control(
            &mut turns,
            &clear(clank_core::turn_policy::Clearing::Run(proof(parent)))
        ),
        Ok("no longer attending 1 thing; any check-in it owed is cancelled".into())
    );
    assert_eq!(entries(&turns), 2, "only the run's own entry");
    assert!(control(&mut turns, &clear(clank_core::turn_policy::Clearing::All)).is_ok());
    assert_eq!(entries(&turns), 0);
}

/// The loop's step at an attendance deadline serves the agent's parked
/// wait again, with no repo change: the work it had received and the
/// attendance quieted is presented once the deadline passes, with the
/// check-in that deadline owes beside it, in the one presentation.
#[tokio::test]
async fn a_parked_wait_is_presented_its_quieted_work_at_the_attendance_deadline() {
    let (repo, author, state) = owed_repo().await;
    let then = crate::cli::turn_custody::now_ms() - 120_000;
    let g = gathered(repo.path(), &author, &state).at(then);
    let mut turns = Turns::new(repo.path().to_path_buf());
    let first = turns.answer(&author, 1, &stop_report(), true, &g).unwrap();
    let presentation = first.presentation().expect("the owed work").clone();
    assert!(
        turns
            .result(&author, 1, TurnResult::Delivered { presentation }, &g)
            .unwrap()
            .is_some()
    );
    attend_sleeper(&mut turns, &author, &g);
    let parked = turns
        .answer(&author, 2, &hooked_stop(then + 1), true, &g.at(then + 1))
        .unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park, "received work is quiet");
    let deadline = turns.next_deadline().expect("the quiet arms a check-in");
    assert_eq!(deadline, then + 60_000);

    let (out, mut queue) = tokio::sync::mpsc::channel(CLIENT_QUEUE);
    let mut clients = vec![Client {
        who: Served::Agent {
            author: author.clone(),
        },
        holder: None,
        out,
        writer: None,
        farewell: None,
        answering: Default::default(),
        shown: Default::default(),
        conn: 2,
        admitted: Default::default(),
        unavailable: false,
        report: Some(Box::new(Reporting {
            report: hooked_stop(then + 1),
            stepped: true,
            reader: None,
        })),
    }];
    let mut recovery =
        crate::cli::recovery::Driver::new(repo.path().to_path_buf(), "/nonexistent".into());
    let mut round = |clients: &mut Vec<Client>, turns: &mut Turns, now| {
        in_clients(clients, |clients| {
            in_custody(turns, &mut recovery, |custody| {
                deadline_round(
                    repo.path(),
                    Some(&state),
                    clients,
                    &mut Sources::hosting(Default::default()),
                    custody,
                    now,
                )
            })
        })
        .1
    };

    round(&mut clients, &mut turns, deadline - 1);
    assert!(queue.try_recv().is_err(), "nothing before the deadline");
    assert_eq!(clients.len(), 1);

    round(&mut clients, &mut turns, deadline);
    let note = queue.try_recv().expect("the parked wait was served");
    assert!(
        note.contains("deliver")
            && note.contains("scheduled work")
            && note.contains("Check-in: declared work \\\"sleeper\\\"")
            && note.contains("clank attend sleeper --expect 2m"),
        "{note}"
    );
    assert!(clients.is_empty(), "a delivery retires the parked report");
    assert!(turns.due_authors(u64::MAX).is_empty(), "not due again");
    assert_eq!(
        turns.next_deadline(),
        turns.state(&author).unwrap().delivery_deadline(),
        "only the presentation's own bound is left"
    );
}

/// A run whose process exits ends its attendance, and the parked wait is
/// served again at once with the work that attendance held quiet: no repo
/// change marks that moment. Claude tells its agent of the run itself, so
/// nothing about the run is shown.
#[tokio::test]
async fn a_run_ending_presents_its_parked_agent_the_work_it_held_quiet() {
    let (repo, author, state) = owed_repo().await;
    let now = crate::cli::turn_custody::now_ms();
    let g = gathered(repo.path(), &author, &state).at(now);
    let mut turns = Turns::new(repo.path().to_path_buf());
    let first = turns.answer(&author, 1, &stop_report(), true, &g).unwrap();
    let presentation = first.presentation().expect("the owed work").clone();
    assert!(
        turns
            .result(&author, 1, TurnResult::Delivered { presentation }, &g)
            .unwrap()
            .is_some()
    );
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    turns
        .attend(
            &author,
            clank_core::turn_policy::AttendRequest::Run {
                session: clank_core::SessionId::parse(SESSION).unwrap(),
                proof: crate::cli::turn_custody::shell_proof(
                    pid,
                    &crate::proc_identity::token_for(pid).expect("the child's token"),
                ),
                desc: "slow build".into(),
                expect: 600_000,
            },
            &g,
        )
        .unwrap();
    let parked = turns
        .answer(&author, 2, &hooked_stop(now + 1), true, &g.at(now + 1))
        .unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park, "received work is quiet");

    let (out, mut queue) = tokio::sync::mpsc::channel(CLIENT_QUEUE);
    let mut clients = vec![Client {
        who: Served::Agent {
            author: author.clone(),
        },
        holder: None,
        out,
        writer: None,
        farewell: None,
        answering: Default::default(),
        shown: Default::default(),
        conn: 2,
        admitted: Default::default(),
        unavailable: false,
        report: Some(Box::new(Reporting {
            report: hooked_stop(now + 1),
            stepped: true,
            reader: None,
        })),
    }];
    let mut recovery =
        crate::cli::recovery::Driver::new(repo.path().to_path_buf(), "/nonexistent".into());
    let mut retire = |clients: &mut Vec<Client>, turns: &mut Turns| {
        in_clients(clients, |clients| {
            in_custody(turns, &mut recovery, |custody| {
                retire_gone_runs(
                    repo.path(),
                    &author,
                    Some(&state),
                    clients,
                    &mut Sources::hosting(Default::default()),
                    custody,
                )
            })
        })
        .1
    };

    retire(&mut clients, &mut turns);
    assert!(queue.try_recv().is_err(), "the run still holds it quiet");
    assert_eq!(clients.len(), 1);

    child.kill().unwrap();
    child.wait().unwrap();
    retire(&mut clients, &mut turns);
    let note = queue.try_recv().expect("the parked wait was served");
    assert!(
        note.contains("deliver") && note.contains("scheduled work"),
        "{note}"
    );
    for run in ["slow build", "run_ended", "run ended"] {
        assert!(!note.contains(run), "{run}: {note}");
    }
    assert!(clients.is_empty(), "a delivery retires the parked report");
    let g = gathered(repo.path(), &author, &state);
    assert!(turns.projection(&author, &g).attended.is_empty());
}

/// [`hooked_stop`] from a Codex session.
fn codex_stop(started: u64, session: &str) -> Report {
    Report::TurnEnd {
        stop: clank_core::turn_policy::TurnEndReport {
            tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
            hook_started: Some(started),
            tool: clank_core::Tool::Codex,
            session: clank_core::SessionId::parse(session).unwrap(),
            place: Default::default(),
            capped: false,
        },
        deadline: u64::MAX,
        questions: Vec::new(),
    }
}

/// A Codex agent bound to [`SESSION`], parked with nothing owed, whose
/// `clank run` of a live `sleep` is registered.
async fn a_parked_codex_run() -> (TempRepo, AgentLabel, Turns, std::process::Child, u64) {
    let (repo, author, _) = timer_repo();
    crate::agent_store::bind_session_to_agent(
        repo.path(),
        &author,
        clank_core::Tool::Codex,
        &clank_core::SessionId::parse(SESSION).unwrap(),
    )
    .unwrap();
    let state = folded(repo.path()).await.unwrap();
    let now = crate::cli::turn_custody::now_ms();
    let g = gathered(repo.path(), &author, &state).at(now);
    let mut turns = Turns::new(repo.path().to_path_buf());
    let child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    turns
        .attend(
            &author,
            clank_core::turn_policy::AttendRequest::Run {
                session: clank_core::SessionId::parse(SESSION).unwrap(),
                proof: crate::cli::turn_custody::shell_proof(
                    pid,
                    &crate::proc_identity::token_for(pid).expect("the child's token"),
                ),
                desc: "slow build".into(),
                expect: 600_000,
            },
            &g,
        )
        .unwrap();
    let parked = turns
        .answer(&author, 1, &codex_stop(now, SESSION), true, &g)
        .unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park, "nothing is owed");
    (repo, author, turns, child, now)
}

/// Codex never continues a parked agent when its background work ends, so
/// the run's end is the monitor's to tell: the parked wait is served at
/// once with one notice naming the run, which claims no exit status.
#[tokio::test]
async fn a_codex_run_ending_wakes_its_parked_agent() {
    let (repo, author, mut turns, mut child, now) = a_parked_codex_run().await;
    let state = folded(repo.path()).await.unwrap();
    let (out, mut queue) = tokio::sync::mpsc::channel(CLIENT_QUEUE);
    let mut clients = vec![Client {
        who: Served::Agent {
            author: author.clone(),
        },
        holder: None,
        out,
        writer: None,
        farewell: None,
        answering: Default::default(),
        shown: Default::default(),
        conn: 1,
        admitted: Default::default(),
        unavailable: false,
        report: Some(Box::new(Reporting {
            report: codex_stop(now, SESSION),
            stepped: true,
            reader: None,
        })),
    }];
    let mut recovery =
        crate::cli::recovery::Driver::new(repo.path().to_path_buf(), "/nonexistent".into());
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = in_clients(&mut clients, |clients| {
        in_custody(&mut turns, &mut recovery, |custody| {
            retire_gone_runs(
                repo.path(),
                &author,
                Some(&state),
                clients,
                &mut Sources::hosting(Default::default()),
                custody,
            )
        })
    })
    .1;
    let note = queue.try_recv().expect("the parked wait was served");
    assert!(note.contains(r#"Run \"slow build\" ended"#), "{note}");
    assert!(
        !note.contains("exit 0") && !note.contains("succeeded"),
        "{note}"
    );
    assert!(clients.is_empty(), "the notice retires the parked report");
}

/// The notice belongs to the session that registered the run: once the
/// label is rebound, the new session's Stop is told nothing about it.
#[tokio::test]
async fn a_codex_run_ending_is_never_told_to_a_rebound_session() {
    const NEXT: &str = "22222222-2222-2222-2222-222222222222";
    let (repo, author, mut turns, mut child, now) = a_parked_codex_run().await;
    let state = folded(repo.path()).await.unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let g = gathered(repo.path(), &author, &state).at(now + 1);
    assert!(turns.end_gone_runs(&author, &g));
    crate::agent_store::bind_session_to_agent(
        repo.path(),
        &author,
        clank_core::Tool::Codex,
        &clank_core::SessionId::parse(NEXT).unwrap(),
    )
    .unwrap();
    let g = gathered(repo.path(), &author, &state).at(now + 2);
    let answer = turns
        .answer(&author, 2, &codex_stop(now + 2, NEXT), true, &g)
        .unwrap();
    assert_eq!(answer.verdict, WireVerdict::Park, "{:?}", answer.verdict);
}

/// `author`'s Claude record holds a prompt and an answer with no end
/// marker: the record alone reads the turn as running.
fn answered_without_an_end(repo: &std::path::Path, author: &AgentLabel) {
    let record = repo.join("record.jsonl");
    std::fs::write(
        &record,
        concat!(
            r#"{"type":"user","promptId":"P","message":{"role":"user","content":"review it"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"FINISHED"}]}}"#,
            "\n",
        ),
    )
    .unwrap();
    let bound = crate::agent_store::binding(repo, author).unwrap().unwrap();
    crate::agent_store::record_transcript(repo, author, &bound.id, &record.display().to_string())
        .unwrap();
    crate::cli::recovery::tests::enable(
        clank_core::Tool::Claude,
        Some(crate::cli::recovery::Transport::Typed),
    );
}

/// The incident through the monitor's own admission, reader and seams: a
/// Stop parks, the round registers it, its hook dies having been handed
/// nothing, and the close the reader hears dates the agent's having no
/// waiter. Its turn is over on the Stop that hook reported, placed in its
/// record as the hook read it, and on nothing else: so it is idle, and
/// nudged once work is owed and the idle settle has passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_park_whose_hook_dies_is_nudged_on_the_stop_it_reported() {
    let (repo, author, timer) = timer_repo();
    answered_without_an_end(repo.path(), &author);
    let state = folded(repo.path()).await.unwrap();
    let mut recovery = recovering(repo.path(), &author);
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let Report::TurnEnd { mut stop, .. } = stop_report() else {
        unreachable!()
    };
    stop.place = crate::cli::wake_repeat::place(
        clank_core::Tool::Claude,
        Some(&repo.path().join("record.jsonl")),
        None,
    );
    assert_eq!(stop.place.turn.as_deref(), Some("P"));
    let report = Report::TurnEnd {
        stop,
        deadline: u64::MAX,
        questions: Vec::new(),
    };
    let hook = Hook::carrying(repo.path(), &author, &report, ours);
    let client = admitted(theirs, repo.path(), &heard_tx).await;
    let conn = client.conn;
    let mut clients = vec![client];
    let mut turns = Turns::new(repo.path().to_path_buf());
    let _leaving = serve(repo.path(), &mut clients, &state, &mut turns);
    let (parked, hook) = tokio::task::spawn_blocking(move || {
        let mut hook = hook;
        (hook.frame(), hook)
    })
    .await
    .unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park);
    let round = |clients: &mut Vec<Client>,
                 turns: &mut Turns,
                 recovery: &mut crate::cli::recovery::Driver| {
        in_custody(turns, recovery, |custody| {
            tend(
                repo.path(),
                clients,
                Some(&state),
                &mut Sources::hosting(Default::default()),
                custody,
            )
        })
    };
    let _ = round(&mut clients, &mut turns, &mut recovery);

    drop(hook.stdin);
    hook.child.join().unwrap();
    let (from, said) = next_heard(&mut heard).await;
    assert_eq!((from, matches!(said, Heard::Closed)), (conn, true));
    let _ = in_custody(&mut turns, &mut recovery, |custody| {
        ended(
            from,
            repo.path(),
            &mut clients,
            Some(&state),
            &mut Sources::hosting(Default::default()),
            custody,
        )
    });
    assert!(turns.state(&author).unwrap().unwatched.is_some());

    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    let now = crate::cli::recovery::unix_now();
    let facts = in_turns(&mut turns, |custody| {
        custody.facts(
            repo.path(),
            &state,
            &mut Sources::hosting(Default::default()),
        )
    })
    .facts;
    recovery.reconcile(facts, now);
    let dir = crate::agent_store::agents_root(repo.path()).join(author.as_str());
    assert_eq!(
        crate::cli::agent_state::load(&dir).unwrap().activity,
        crate::cli::agent_state::Activity::Idle
    );
    let nudges = |recovery: &mut crate::cli::recovery::Driver, at| {
        recovery
            .due(at, |_, _| crate::cli::recovery::Gate::Go)
            .into_iter()
            .filter(|a| matches!(a, crate::cli::recovery::Act::Dispatch { .. }))
            .count()
    };
    assert_eq!(nudges(&mut recovery, now + 179), 0);
    assert_eq!(nudges(&mut recovery, now + 180), 1);
}

/// A park the monitor answered with work its hook delivered records no
/// loss when that hook's connection then closes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_park_that_delivered_records_no_loss() {
    let (repo, author, timer) = timer_repo();
    answered_without_an_end(repo.path(), &author);
    let state = folded(repo.path()).await.unwrap();
    let mut recovery = recovering(repo.path(), &author);
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let hook = Hook::carrying(repo.path(), &author, &stop_report(), ours);
    let client = admitted(theirs, repo.path(), &heard_tx).await;
    let conn = client.conn;
    let mut clients = vec![client];
    let mut turns = Turns::new(repo.path().to_path_buf());
    let _leaving = serve(repo.path(), &mut clients, &state, &mut turns);
    let (parked, hook) = tokio::task::spawn_blocking(move || {
        let mut hook = hook;
        (hook.frame(), hook)
    })
    .await
    .unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park);
    let _ = in_custody(&mut turns, &mut recovery, |custody| {
        tend(
            repo.path(),
            &mut clients,
            Some(&state),
            &mut Sources::hosting(Default::default()),
            custody,
        )
    });

    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    let _leaving = serve(repo.path(), &mut clients, &state, &mut turns);
    let (woke, mut hook) = tokio::task::spawn_blocking(move || {
        let mut hook = hook;
        (hook.frame(), hook)
    })
    .await
    .unwrap();
    let presentation = woke.presentation().expect("presented").clone();
    hook.answer(&TurnResult::Delivered { presentation });
    let (from, Heard::Line(line)) = next_heard(&mut heard).await else {
        panic!("the result");
    };
    let g = gathered(repo.path(), &author, &state);
    turns
        .result(&author, from, serde_json::from_str(&line).unwrap(), &g)
        .unwrap();
    drop(hook.stdin);
    hook.child.join().unwrap();
    let (from, said) = next_heard(&mut heard).await;
    assert_eq!((from, matches!(said, Heard::Closed)), (conn, true));
    let _ = in_custody(&mut turns, &mut recovery, |custody| {
        ended(
            from,
            repo.path(),
            &mut clients,
            Some(&state),
            &mut Sources::hosting(Default::default()),
            custody,
        )
    });
    assert_eq!(turns.state(&author).unwrap().unwatched, None);
}

/// The hook's host for a PostCompact: Claude's payload on stdin, each
/// carrier started in this process and its monitor end handed to the test,
/// and the exit code kept.
struct Compacting {
    /// What the host clock reads when the hook starts.
    now: u64,
    stdin: String,
    spawner: Reaching,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit: Option<i32>,
}

struct Reaching(std::sync::mpsc::Sender<std::os::unix::net::UnixStream>);

impl crate::cli::stop_hook::Spawn for Reaching {
    fn spawn(
        &self,
        repo: &std::path::Path,
        label: &AgentLabel,
        _: &str,
        _: clank_core::Tool,
        report: &Report,
    ) -> Result<crate::cli::stop_hook::OwnedWait, String> {
        use tokio::net::unix::pipe;
        let (owner_read, owner_write) = std::io::pipe().unwrap();
        let (frames_read, frames_write) = std::io::pipe().unwrap();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        carrier(repo, label, owner_read, frames_write, vec![ours]);
        self.0.send(theirs).unwrap();
        crate::cli::stop_hook::OwnedWait::over(
            None,
            Box::new(pipe::Sender::from_owned_fd(owner_write.into()).unwrap()),
            Box::new(pipe::Receiver::from_owned_fd(frames_read.into()).unwrap()),
            None,
            report,
        )
    }
}

impl crate::cli::stop_hook::Host for Compacting {
    fn now_ms(&self) -> u64 {
        self.now
    }
    fn input(&mut self) -> Result<String, String> {
        Ok(self.stdin.clone())
    }
    fn authority(&self) -> crate::upgrade::Authority {
        crate::upgrade::Authority::unwatched()
    }
    fn become_installed(&self, _: &std::path::Path) -> std::io::Error {
        panic!("nothing is installed over a test")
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
}

/// The PostCompact entry `clank setup` installs, run from its own argv on
/// Claude's payload over the idle-compaction record: its wait is admitted
/// as the agent's one park, replacing the Stop's, and parks; work logged
/// later is delivered on it, the hook exits 2, and its receipt commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compaction_rearms_the_park_that_replaces_the_stops() {
    let (repo, author, timer) = timer_repo();
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["init", "--quiet"])
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let root = dunce::canonicalize(repo.path()).unwrap();
    let root = root.as_path();
    let state = folded(root).await.unwrap();
    let mut turns = Turns::new(root.to_path_buf());
    let mut recovery = crate::cli::recovery::Driver::new("/".into(), "/nonexistent-home".into());
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let mut clients = Vec::new();
    let mut hosted = std::collections::BTreeMap::new();
    let mut admit = |clients: &mut Vec<Client>, client: Client, turns: &mut Turns| {
        let mut leaving = in_sources(&mut hosted, &mut Vec::new(), |sources| {
            in_custody(turns, &mut recovery, |custody| {
                admit_into(root, clients, client, Some(&state), sources, custody)
            })
        });
        leaving.extend(in_sources(&mut hosted, &mut Vec::new(), |sources| {
            in_custody(turns, &mut recovery, |custody| {
                tend(root, clients, Some(&state), sources, custody)
            })
        }));
        leaving
    };

    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut stop = Hook::carrying(root, &author, &stop_report(), ours);
    let client = admitted(theirs, root, &heard_tx).await;
    let mut leaving = admit(&mut clients, client, &mut turns);
    leaving.extend(serve(root, &mut clients, &state, &mut turns));
    let (parked, mut stop) = tokio::task::spawn_blocking(move || (stop.frame(), stop))
        .await
        .unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park);

    let profile = tempfile::tempdir().unwrap();
    crate::cli::setup::install_provider(
        &profile.path().join("home"),
        clank_core::Tool::Claude,
        profile.path(),
        true,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();
    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(profile.path().join("settings.json")).unwrap(),
    )
    .unwrap();
    let [entry] = crate::cli::setup::clank_hook_entries(&settings, "PostCompact")[..] else {
        panic!("one PostCompact entry: {settings}");
    };
    assert_eq!(entry["asyncRewake"], true, "{entry}");
    let argv = shell_words::split(entry["command"].as_str().unwrap()).unwrap();
    let crate::cli::command::Command::StopHook(args) =
        <crate::cli::command::Cli as clap::Parser>::try_parse_from(argv)
            .unwrap()
            .command
    else {
        panic!("the entry runs stop-hook");
    };
    let transcript = root.join("t.jsonl");
    std::fs::write(
        &transcript,
        include_str!("../../../tests/fixtures/claude_idle_compaction.jsonl"),
    )
    .unwrap();
    let (carriers, reached) = std::sync::mpsc::channel();
    let mut host = Compacting {
        now: 1_794_355_246_100,
        stdin: serde_json::json!({
            "session_id": SESSION,
            "transcript_path": transcript,
            "cwd": root,
            "hook_event_name": "PostCompact",
            "trigger": "auto",
            "compact_summary": "summary",
        })
        .to_string(),
        spawner: Reaching(carriers),
        stdout: Vec::new(),
        stderr: Vec::new(),
        exit: None,
    };
    let hook = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(crate::cli::stop_hook::run(args, &mut host))
            .unwrap();
        host
    });
    let theirs = tokio::task::spawn_blocking(move || {
        reached.recv_timeout(std::time::Duration::from_secs(10))
    })
    .await
    .unwrap()
    .expect("the PostCompact hook carries a wait");
    let client = admitted(theirs, root, &heard_tx).await;
    let conn = client.conn;
    assert!(matches!(
        client.report.as_ref().map(|r| &r.report),
        Some(Report::Compacted { stop, .. })
            if stop.place.turn.as_deref() == Some("39853d54-8cd0-40a0-ac97-a8fd8111f7a6")
                && stop.hook_started == Some(1_794_355_246_100)
    ));
    leaving.extend(admit(&mut clients, client, &mut turns));
    assert_eq!(
        clients.iter().map(|c| c.conn).collect::<Vec<_>>(),
        [conn],
        "one park per agent session: the newer"
    );
    let (replaced, stop) = tokio::task::spawn_blocking(move || (stop.frame(), stop))
        .await
        .unwrap();
    assert_eq!(
        replaced.verdict,
        WireVerdict::Silent {
            why: clank_core::SilentReason::StaleBinding
        }
    );
    leaving.extend(serve(root, &mut clients, &state, &mut turns));
    assert_eq!(clients.len(), 1, "the re-armed report parks");

    log_timer_event(root, &timer);
    let state = folded(root).await.unwrap();
    leaving.extend(serve(root, &mut clients, &state, &mut turns));
    assert!(clients.is_empty(), "the wake retires the report");
    let said = loop {
        match next_heard(&mut heard).await {
            (from, said) if from == conn => break said,
            _ => {}
        }
    };
    let Heard::Line(line) = said else {
        panic!("the hook's result comes before the close");
    };
    let result: TurnResult = serde_json::from_str(&line).unwrap();
    assert!(matches!(result, TurnResult::Delivered { .. }), "{result:?}");
    let from = conn;
    let g = gathered(root, &author, &state);
    let commit = turns.result(&author, from, result, &g).unwrap();
    assert!(commit.is_some(), "the delivery commits its receipt");

    let host = tokio::task::spawn_blocking(move || hook.join().unwrap())
        .await
        .unwrap();
    assert_eq!(host.exit, Some(clank_core::CLAUDE_CONTINUATION_EXIT));
    assert!(
        String::from_utf8_lossy(&host.stderr).contains("scheduled work"),
        "{:?}",
        String::from_utf8_lossy(&host.stderr)
    );
    stop.child.join().unwrap();
    for writer in leaving {
        let _ = writer.await;
    }
}

/// A compaction's re-arm is the park again, not a Stop: the run the agent
/// attends still quiets the work the session received, and its check-in
/// is owed when it was.
#[tokio::test]
async fn a_compactions_rearm_keeps_what_the_attendance_quiets() {
    let (repo, author, timer) = timer_repo();
    let state = folded(repo.path()).await.unwrap();
    let (mut turns, due) = attended(repo.path(), &author, &state);
    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    let g = gathered(repo.path(), &author, &state);
    let shown = turns.answer(&author, 2, &stop_report(), true, &g).unwrap();
    let presentation = shown.presentation().expect("the work is presented").clone();
    turns
        .result(&author, 2, TurnResult::Delivered { presentation }, &g)
        .unwrap();

    let Report::TurnEnd { stop, deadline, .. } = stop_report() else {
        unreachable!()
    };
    let rearm = Report::Compacted {
        stop: clank_core::turn_policy::TurnEndReport { ..stop },
        deadline,
    };
    let frame = turns.answer(&author, 3, &rearm, true, &g).unwrap();
    assert_eq!(frame.verdict, WireVerdict::Park, "{frame:?}");
    assert_eq!(turns.next_deadline(), Some(due));
}

/// The loop's own step at a presentation's bound. A wake handed to a
/// carrier that never answers holds the agent's recovery only until
/// [`clank_core::turn_policy::DELIVERY_RESULT_WITHIN`] has passed: then
/// the loop fails it, nothing is in flight or due, and the gate a nudge
/// asks lets recovery through.
#[tokio::test]
async fn the_loop_gives_up_a_presentation_its_carrier_never_answered_for() {
    use crate::cli::recovery::Gate;
    let (repo, author, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = Sources::hosting(Default::default()).gather(
        repo.path(),
        Some(&state),
        &author,
        &mut Reading::afresh(),
    );
    let shown = turns.answer(&author, 1, &stop_report(), true, &g).unwrap();
    assert!(shown.presentation().is_some(), "{shown:?}");
    let expires = turns.next_deadline().expect("the result has a bound");
    let owed = Sources::hosting(Default::default())
        .owed_now(repo.path(), &state, &author)
        .expect("no log is held");
    let mut recovery =
        crate::cli::recovery::Driver::new(repo.path().to_path_buf(), "/nonexistent".into());
    let mut clients = Vec::new();
    let mut round = |turns: &mut Turns, now| {
        drop(
            in_clients(&mut clients, |clients| {
                in_custody(turns, &mut recovery, |custody| {
                    expire_deliveries(
                        repo.path(),
                        Some(&state),
                        clients,
                        &mut Sources::hosting(Default::default()),
                        custody,
                        now,
                    )
                })
            })
            .1,
        )
    };

    round(&mut turns, expires - 1);
    assert!(turns.presenting(&author), "inside its bound");
    assert_eq!(
        recovery_look(
            repo.path(),
            &Clients::new(),
            &mut turns,
            &author,
            SESSION,
            &owed
        ),
        Err(crate::cli::recovery::Hold::Delivering),
        "being delivered"
    );

    round(&mut turns, expires);
    assert!(!turns.presenting(&author), "given up at the bound");
    assert_eq!(turns.next_deadline(), None, "and never due again");
    assert_eq!(
        recovery_gate(
            repo.path(),
            &Clients::new(),
            &mut turns,
            &author,
            SESSION,
            &owed
        ),
        Gate::Go,
        "the agent moves to recovery"
    );
}

/// A payload recorded under `core/tests/fixtures/claude/`, as Claude
/// would send it for [`SESSION`] working in `root`.
fn recorded_payload(fixture: &str, root: &std::path::Path) -> serde_json::Value {
    let path = format!(
        "{}/../core/tests/fixtures/claude/{fixture}",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut payload: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    payload["session_id"] = SESSION.into();
    payload["cwd"] = root.to_str().unwrap().into();
    payload
}

/// The agent's Stop at hook time `at`, listing what `payload` lists.
fn listing_stop(payload: &serde_json::Value, at: u64) -> Report {
    Report::TurnEnd {
        stop: clank_core::turn_policy::TurnEndReport {
            tasks: clank_core::turn_policy::TaskSnapshot::Known(
                serde_json::from_value(payload["background_tasks"].clone()).unwrap(),
            ),
            hook_started: Some(at),
            tool: clank_core::Tool::Claude,
            session: clank_core::SessionId::parse(SESSION).unwrap(),
            place: Default::default(),
            capped: false,
        },
        deadline: u64::MAX,
        questions: Vec::new(),
    }
}

/// The monitor a subagent's hook reaches: what it holds, and the round it
/// runs when a report arrives.
struct Reached<'a> {
    root: &'a std::path::Path,
    author: &'a AgentLabel,
    state: &'a crate::repo_state::RepoState,
    clients: Vec<Client>,
    turns: Turns,
    recovery: crate::cli::recovery::Driver,
    heard: tokio::sync::mpsc::UnboundedSender<(u64, Heard)>,
    leaving: Vec<tokio::task::JoinHandle<Wrote>>,
}

impl Reached<'_> {
    /// Run `command`, an entry setup installed, as Claude would: on
    /// `payload`, its clock reading `now`. Its report is admitted and
    /// served as the loop serves a newcomer's, and the hook must then be
    /// gone with exit 0 and nothing written.
    async fn subagent_hook(&mut self, command: &str, payload: serde_json::Value, now: u64) {
        let crate::cli::command::Command::StopHook(args) =
            <crate::cli::command::Cli as clap::Parser>::try_parse_from(
                shell_words::split(command).unwrap(),
            )
            .unwrap()
            .command
        else {
            panic!("the entry runs stop-hook");
        };
        let (carriers, reached) = std::sync::mpsc::channel();
        let mut host = Compacting {
            now,
            stdin: payload.to_string(),
            spawner: Reaching(carriers),
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit: None,
        };
        let hook = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(crate::cli::stop_hook::run(args, &mut host))
                .unwrap();
            host
        });
        let theirs = tokio::task::spawn_blocking(move || {
            reached.recv_timeout(std::time::Duration::from_secs(10))
        })
        .await
        .unwrap()
        .expect("the hook carries its report");
        let client = admitted(theirs, self.root, &self.heard).await;
        assert!(client.holder.is_none(), "it holds nothing for the session");
        assert!(waiter(&client).is_none(), "and is nobody's waiter");
        let parked: Vec<u64> = self.clients.iter().map(|c| c.conn).collect();
        self.leaving
            .extend(in_custody(&mut self.turns, &mut self.recovery, |custody| {
                admit_into(
                    self.root,
                    &mut self.clients,
                    client,
                    Some(self.state),
                    &mut Sources::hosting(Default::default()),
                    custody,
                )
            }));
        assert_eq!(
            self.clients.iter().map(|c| c.conn).collect::<Vec<_>>()[..parked.len()],
            parked[..],
            "it supersedes no wait"
        );
        self.leaving
            .extend(in_custody(&mut self.turns, &mut self.recovery, |custody| {
                tend(
                    self.root,
                    &mut self.clients,
                    Some(self.state),
                    &mut Sources::hosting(Default::default()),
                    custody,
                )
            }));
        self.leaving
            .extend(in_custody(&mut self.turns, &mut self.recovery, |custody| {
                serve_newcomer(
                    self.root,
                    &mut self.clients,
                    Some(self.state),
                    self.author,
                    true,
                    &mut Sources::hosting(Default::default()),
                    custody,
                )
            }));
        let host = tokio::task::spawn_blocking(move || hook.join().unwrap())
            .await
            .unwrap();
        assert_eq!(host.exit, Some(clank_core::HOOK_OK_EXIT), "{command}");
        assert!(
            host.stdout.is_empty() && host.stderr.is_empty(),
            "{command}: {:?} {:?}",
            String::from_utf8_lossy(&host.stdout),
            String::from_utf8_lossy(&host.stderr)
        );
    }

    fn phase(&self) -> Option<clank_core::turn_policy::Phase> {
        let state = self.turns.state(self.author)?;
        state.attendances.first()?.phase().cloned()
    }

    /// What the published state says the agent's one attendance rests on.
    fn shown(&self) -> Vec<Option<String>> {
        let dir = crate::agent_store::agents_root(self.root).join(self.author.as_str());
        crate::cli::agent_state::load(&dir)
            .unwrap()
            .attending
            .into_iter()
            .map(|a| a.rests_on)
            .collect()
    }
}

/// The SubagentStop and SubagentStart entries `clank setup` installs, run
/// from their own argv on the recorded payloads against an agent parked
/// with received work quiet behind its declaration. A's first stop binds
/// the declaration and parks it on A's shell, which status then names;
/// the agent's own Stop, which no longer lists A, parks; B's stop and A's
/// resume change nothing the agent holds; and A's last stop ends the
/// attendance and hands the quiet work to the parked wait in the same
/// round, with no Stop of the agent's. No hook is ever the agent's
/// waiter, takes its park's place, or touches the Stop it reported, and
/// each exits 0 having written nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_subagent_hooks_hold_a_parked_agents_work_and_release_it_with_no_stop() {
    let (repo, author, timer) = timer_repo();
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["init", "--quiet"])
        .status()
        .unwrap()
        .success();
    assert!(ok);
    log_timer_event(repo.path(), &timer);
    let root = dunce::canonicalize(repo.path()).unwrap();
    let root = root.as_path();
    let state = folded(root).await.unwrap();
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let mut monitor = Reached {
        root,
        author: &author,
        state: &state,
        clients: Vec::new(),
        turns: Turns::new(root.to_path_buf()),
        recovery: recovering(root, &author),
        heard: heard_tx.clone(),
        leaving: Vec::new(),
    };

    let profile = tempfile::tempdir().unwrap();
    crate::cli::setup::install_provider(
        &profile.path().join("home"),
        clank_core::Tool::Claude,
        profile.path(),
        true,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();
    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(profile.path().join("settings.json")).unwrap(),
    )
    .unwrap();
    let command = |event: &str| {
        let [entry] = crate::cli::setup::clank_hook_entries(&settings, event)[..] else {
            panic!("one {event} entry: {settings}");
        };
        entry["command"].as_str().unwrap().to_string()
    };
    let (on_stop, on_start) = (command("SubagentStop"), command("SubagentStart"));

    let parks = recorded_payload("subagent_stop_a_parks.json", root);
    let child = parks["agent_id"].as_str().unwrap().to_string();
    let now = crate::cli::turn_custody::now_ms();
    let g = gathered(root, &author, &state);
    // Not recorded: an earlier Stop of the session, which showed its
    // monitor task and was handed the owed event.
    let mut earlier = parks.clone();
    earlier["background_tasks"] = serde_json::json!([parks["background_tasks"][0]]);
    let first = monitor
        .turns
        .answer(&author, 1, &listing_stop(&earlier, now - 600_000), true, &g)
        .unwrap();
    let presentation = first.presentation().expect("the owed event").clone();
    assert!(
        monitor
            .turns
            .result(&author, 1, TurnResult::Delivered { presentation }, &g)
            .unwrap()
            .is_some()
    );
    attend_named(
        &mut monitor.turns,
        &author,
        "probe-A background sleeper",
        &g,
    );

    let start = serde_json::json!({
        "session_id": SESSION,
        "transcript_path": "/REDACTED/transcript.jsonl",
        "cwd": root,
        "hook_event_name": "SubagentStart",
        "agent_id": child,
        "agent_type": "general-purpose",
    });
    monitor.subagent_hook(&on_start, start.clone(), now).await;
    let begun = monitor.turns.state(&author).unwrap();
    assert_eq!(begun.starts.get(&child), Some(&Some(now)), "remembered");
    assert_eq!(begun.attendances[0].task(), None, "a start binds nothing");

    monitor.subagent_hook(&on_stop, parks, now + 100).await;
    let shell = "waiting on shell \"Sleep 240 seconds as a background timing probe\" \
                 (may be yours)";
    assert_eq!(monitor.shown(), [Some(shell.to_string())]);

    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let stop = listing_stop(
        &recorded_payload("stop_a_parked_b_running.json", root),
        now + 150,
    );
    let mut park = Hook::carrying(root, &author, &stop, ours);
    let client = admitted(theirs, root, &heard_tx).await;
    let conn = client.conn;
    monitor.leaving.extend(in_custody(
        &mut monitor.turns,
        &mut monitor.recovery,
        |custody| {
            admit_into(
                root,
                &mut monitor.clients,
                client,
                Some(&state),
                &mut Sources::hosting(Default::default()),
                custody,
            )
        },
    ));
    monitor.leaving.extend(in_custody(
        &mut monitor.turns,
        &mut monitor.recovery,
        |custody| {
            tend(
                root,
                &mut monitor.clients,
                Some(&state),
                &mut Sources::hosting(Default::default()),
                custody,
            )
        },
    ));
    monitor.leaving.extend(serve(
        root,
        &mut monitor.clients,
        &state,
        &mut monitor.turns,
    ));
    let (parked, mut park) = tokio::task::spawn_blocking(move || (park.frame(), park))
        .await
        .unwrap();
    assert_eq!(
        parked.verdict,
        WireVerdict::Park,
        "A is absent and attended"
    );
    let reported = monitor.turns.state(&author).unwrap().stopped.clone();
    assert!(reported.is_some());
    let held = |monitor: &Reached<'_>| {
        let waiting = waiters(&monitor.clients, Duration::MAX);
        (
            monitor.clients.iter().map(|c| c.conn).collect::<Vec<_>>(),
            waiting.connected.get(&author).map_or(0, Vec::len),
            monitor.turns.state(&author).unwrap().stopped.clone(),
            monitor.turns.state(&author).unwrap().unwatched,
        )
    };
    let parked_as = (vec![conn], 1, reported, None);
    assert_eq!(held(&monitor), parked_as);

    let finishes = recorded_payload("subagent_stop_b_finished.json", root);
    monitor.subagent_hook(&on_stop, finishes, now + 3_000).await;
    assert_eq!(held(&monitor), parked_as, "another subagent's stop");
    assert_eq!(monitor.shown(), [Some(shell.to_string())]);

    monitor.subagent_hook(&on_start, start, now + 242_000).await;
    assert_eq!(held(&monitor), parked_as, "A's resume");
    assert_eq!(monitor.phase(), Some(clank_core::turn_policy::Phase::Live));
    assert_eq!(monitor.shown(), [None]);

    let last = recorded_payload("subagent_stop_a_final.json", root);
    monitor.subagent_hook(&on_stop, last, now + 242_500).await;
    assert_eq!(monitor.phase(), None, "the attendance is over");
    assert!(
        monitor.clients.is_empty(),
        "the delivery retires the park in the round the stop arrived in"
    );
    assert!(monitor.shown().is_empty());
    let (woke, mut park) = tokio::task::spawn_blocking(move || (park.frame(), park))
        .await
        .unwrap();
    let presentation = woke.presentation().expect("the quiet work").clone();
    assert!(
        woke.rendered
            .as_deref()
            .is_some_and(|t| t.contains("scheduled work")),
        "{woke:?}"
    );
    park.answer(&TurnResult::Delivered { presentation });
    let said = loop {
        match next_heard(&mut heard).await {
            (from, said) if from == conn => break said,
            _ => {}
        }
    };
    let Heard::Line(line) = said else {
        panic!("the park's result comes before its close");
    };
    let result: TurnResult = serde_json::from_str(&line).unwrap();
    assert!(
        monitor
            .turns
            .result(&author, conn, result, &g)
            .unwrap()
            .is_some(),
        "the delivery commits"
    );
    park.child.join().unwrap();
    for writer in std::mem::take(&mut monitor.leaving) {
        let _ = writer.await;
    }
}

const OTHER_SESSION: &str = "session-other";

/// [`owed_repo`] with a second agent, `other`, bound to [`OTHER_SESSION`],
/// and `claude` told of an outage.
async fn two_agents_claude_told() -> (TempRepo, [AgentLabel; 2], crate::repo_state::RepoState) {
    let (repo, claude, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let other = AgentLabel::parse("other").unwrap();
    crate::cli::agent::add_repo_roster_agent(
        repo.path(),
        &other,
        crate::cli::teams_config::AgentDescription {
            tool: clank_core::Tool::Claude,
            launch: None,
            initial_prompt: None,
        },
        crate::cli::teams_config::RosterRole::Commit,
    )
    .unwrap();
    crate::agent_store::bind_session_to_agent(
        repo.path(),
        &other,
        clank_core::Tool::Claude,
        &clank_core::SessionId::parse(OTHER_SESSION).unwrap(),
    )
    .unwrap();
    // Unset, it would fall back to the running user's `~/.clank` default.
    crate::agent_store::set_auto_mode(repo.path(), &other, clank_core::AutoMode::On).unwrap();
    crate::agent_store::told_of_an_outage(repo.path(), &claude, SESSION);
    let state = folded(repo.path()).await.unwrap();
    (repo, [claude, other], state)
}

fn told(repo: &std::path::Path, author: &AgentLabel) -> bool {
    crate::agent_store::state::State::load(
        &crate::agent_store::agents_root(repo).join(author.as_str()),
    )
    .unwrap()
    .current::<serde_json::Value>(crate::agent_store::Bound::Outage)
    .unwrap()
    .is_some()
}

/// Serve each agent's first Stop over a real writer, then retire, on a
/// thread of its own; what each agent's end of its socket read comes back.
/// `None` when that took longer than any serve can, which is the monitor
/// waiting on a lock.
fn served_then_retired(
    repo: &std::path::Path,
    state: crate::repo_state::RepoState,
    authors: &[AgentLabel; 2],
) -> Option<(Shutdown, Vec<String>)> {
    let (repo, authors) = (repo.to_path_buf(), authors.clone());
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let outcome = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let mut clients = Vec::new();
                let mut theirs = Vec::new();
                for (conn, (author, session)) in
                    authors.iter().zip([SESSION, OTHER_SESSION]).enumerate()
                {
                    let (ours, their) = tokio::net::UnixStream::pair().unwrap();
                    let (out, queued) = tokio::sync::mpsc::channel(CLIENT_QUEUE);
                    let mut report = stop_report();
                    if let Report::TurnEnd { stop, .. } = &mut report {
                        stop.session = clank_core::SessionId::parse(session).unwrap();
                    }
                    clients.push(Client {
                        who: Served::Agent {
                            author: author.clone(),
                        },
                        holder: None,
                        out,
                        writer: Some(tokio::spawn(write_to(ours, queued, author.to_string()))),
                        farewell: None,
                        answering: Default::default(),
                        shown: Default::default(),
                        conn: conn as u64 + 1,
                        admitted: Default::default(),
                        unavailable: false,
                        report: Some(Box::new(Reporting {
                            report,
                            stepped: false,
                            reader: None,
                        })),
                    });
                    theirs.push(their);
                }
                let mut turns = Turns::new(repo.clone());
                let leaving = serve(&repo, &mut clients, &state, &mut turns);
                let shutdown = retire(
                    clients,
                    leaving,
                    Vec::new(),
                    Duration::from_secs(10),
                    Duration::from_millis(500),
                    0,
                )
                .await;
                let mut read = Vec::new();
                for mut their in theirs {
                    use tokio::io::AsyncReadExt;
                    let mut buf = String::new();
                    their.read_to_string(&mut buf).await.unwrap();
                    read.push(buf);
                }
                (shutdown, read)
            });
        let _ = done.send(outcome);
    });
    finished.recv_timeout(Duration::from_secs(60)).ok()
}

/// Another process holding an agent's state lock for the whole serve
/// (through the test-only registry, so no descriptor of it can leak into
/// a child) stalls nothing: both agents' reports are served and the
/// monitor retires while the lock is held, the held agent's turn record
/// and outage notice left as they were. Its release wakes the loop, whose
/// retry writes the turn record it left unwritten.
#[test]
fn a_held_state_lock_stalls_no_serve_and_its_release_writes_what_it_left() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (repo, authors, state) = runtime.block_on(two_agents_claude_told());
    let claude = crate::agent_store::agents_root(repo.path()).join("claude");
    let before = crate::cli::turn_custody::load_stored(&claude);
    let held = crate::cli::github::log::tests::hold_paths(std::slice::from_ref(&claude));

    let (shutdown, read) = served_then_retired(repo.path(), state.clone(), &authors)
        .expect("the monitor waited on the agent's state lock");
    assert!(
        matches!(
            shutdown,
            Shutdown::ReadyToRelease(Retired { drained: 2, .. })
        ),
        "{shutdown:?}"
    );
    for (author, read) in authors.iter().zip(&read) {
        assert!(
            read.contains(r#""t":"verdict""#),
            "{author} was served: {read:?}"
        );
    }
    assert!(told(repo.path(), &authors[0]), "nothing was cleared");
    assert_eq!(
        crate::cli::turn_custody::load_stored(&claude),
        before,
        "nothing was written under the held lock"
    );
    assert!(
        crate::cli::github::log::found_held()
            .iter()
            .any(|(path, _)| path == &claude),
        "the loop waits for its release"
    );

    served_retried_then_retired(repo.path(), state, &authors, move || held.release());
    let written = crate::cli::turn_custody::load_stored(&claude)
        .expect("the retry wrote the turn record the held lock left");
    assert_eq!(written.binding.as_str(), SESSION);
    assert_ne!(Some(written), before);
}

/// A process holding `blocks.lock` for the whole test stalls no serve: with
/// a block pending, each agent's report is served held back by it, and once
/// the block is gone each is served without it, the monitor retiring after
/// each serve, and recovery's facts are gathered, all before the lock is
/// released.
#[test]
fn a_held_blocks_lock_stalls_no_serve() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (repo, authors, state) = runtime.block_on(two_agents_claude_told());
    crate::cli::block::asked(repo.path(), "claude", "pause", "Proceed?");
    let holding = repo.path().to_path_buf();
    let (held_tx, held) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _lock = crate::cli::block::lock(&holding).unwrap();
        held_tx.send(()).unwrap();
        let _ = released.recv();
    });
    held.recv().unwrap();

    let (shutdown, held_back) = served_then_retired(repo.path(), state.clone(), &authors)
        .expect("the monitor waited on the blocks lock with a block pending");
    assert!(
        matches!(
            shutdown,
            Shutdown::ReadyToRelease(Retired { drained: 2, .. })
        ),
        "{shutdown:?}"
    );
    assert!(
        held_back[0].contains("blocked: pause") && held_back[0].contains("timer:"),
        "the block holds the master's report back: {held_back:?}"
    );

    std::fs::remove_file(repo.path().join(".clank/blocks/pause.md")).unwrap();
    let state_for_facts = state.clone();
    let (shutdown, free) = served_then_retired(repo.path(), state, &authors)
        .expect("the monitor waited on the blocks lock with no block pending");
    assert!(
        matches!(
            shutdown,
            Shutdown::ReadyToRelease(Retired { drained: 2, .. })
        ),
        "{shutdown:?}"
    );
    assert!(
        free[0].contains("timer:") && !free[0].contains("blocked:"),
        "{free:?}"
    );

    let (facts_repo, facts_state) = (repo.path().to_path_buf(), state_for_facts);
    let (facts_tx, facts) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut turns = Turns::new(facts_repo.clone());
        let found = in_turns(&mut turns, |custody| {
            custody.facts(
                &facts_repo,
                &facts_state,
                &mut Sources::hosting(Default::default()),
            )
        })
        .facts;
        let _ = facts_tx.send(found.len());
    });
    assert!(
        facts.recv_timeout(Duration::from_secs(60)).is_ok(),
        "recovery waited on the blocks lock"
    );

    release.send(()).unwrap();
    holder.join().unwrap();
}

/// A client the monitor still holds after a pass.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Held {
    answered: bool,
    unavailable: bool,
}

/// Each agent's first Stop served over a real writer, then `between`,
/// then the contention retry, then retirement, on a thread of its own;
/// what each agent's end read comes back, with how each agent's client
/// was held, in `authors`' order, after the first serve and after the
/// retry: `None` once it has left.
fn served_retried_then_retired(
    repo: &std::path::Path,
    state: crate::repo_state::RepoState,
    authors: &[AgentLabel; 2],
    between: impl FnOnce() + Send + 'static,
) -> (Vec<String>, [Option<Held>; 2], [Option<Held>; 2]) {
    let (repo, authors) = (repo.to_path_buf(), authors.clone());
    crate::cli::github::log::tests::within("the serve", move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let mut clients = Vec::new();
                let mut theirs = Vec::new();
                for (conn, (author, session)) in
                    authors.iter().zip([SESSION, OTHER_SESSION]).enumerate()
                {
                    let (ours, their) = tokio::net::UnixStream::pair().unwrap();
                    let (out, queued) = tokio::sync::mpsc::channel(CLIENT_QUEUE);
                    let mut report = stop_report();
                    if let Report::TurnEnd { stop, .. } = &mut report {
                        stop.session = clank_core::SessionId::parse(session).unwrap();
                    }
                    clients.push(Client {
                        who: Served::Agent {
                            author: author.clone(),
                        },
                        holder: None,
                        out,
                        writer: Some(tokio::spawn(write_to(ours, queued, author.to_string()))),
                        farewell: None,
                        answering: Default::default(),
                        shown: Default::default(),
                        conn: conn as u64 + 1,
                        admitted: Default::default(),
                        unavailable: false,
                        report: Some(Box::new(Reporting {
                            report,
                            stepped: false,
                            reader: None,
                        })),
                    });
                    theirs.push(their);
                }
                let mut turns = Turns::new(repo.clone());
                let held = |clients: &[Client]| {
                    authors.clone().map(|author| {
                        clients
                            .iter()
                            .find(|c| matches!(&c.who, Served::Agent { author: a } if a == &author))
                            .map(|c| Held {
                                answered: c.report.as_ref().is_some_and(|r| r.stepped),
                                unavailable: c.unavailable,
                            })
                    })
                };
                let mut leaving = serve(&repo, &mut clients, &state, &mut turns);
                let first = held(&clients);
                between();
                leaving.extend(
                    in_clients(&mut clients, |clients| {
                        in_sources(&mut Default::default(), &mut Vec::new(), |sources| {
                            in_turns(&mut turns, |custody| {
                                retry_contended(&repo, Some(&state), clients, sources, custody)
                            })
                        })
                    })
                    .1,
                );
                let retried = held(&clients);
                let _ = retire(
                    clients,
                    leaving,
                    Vec::new(),
                    Duration::from_secs(10),
                    Duration::from_millis(500),
                    0,
                )
                .await;
                let mut read = Vec::new();
                for mut their in theirs {
                    use tokio::io::AsyncReadExt;
                    let mut buf = String::new();
                    their.read_to_string(&mut buf).await.unwrap();
                    read.push(buf);
                }
                (read, first, retried)
            })
    })
}

/// `claude`'s one event log in [`two_agents_claude_told`]: its events
/// directory and source key.
fn claude_log(repo: &std::path::Path) -> (std::path::PathBuf, String) {
    let events = crate::agent_store::agents_root(repo).join("claude/events");
    let key = std::fs::read_dir(&events)
        .unwrap()
        .filter_map(|e| {
            let path = e.unwrap().path();
            (path.extension()? == "jsonl").then(|| path.file_stem()?.to_str().map(str::to_owned))?
        })
        .next()
        .expect("claude's timer log");
    (events, key)
}

/// A process holding an agent's event log for the whole test stalls no
/// serve: `claude`, whose work is then unknown, is held unanswered, told
/// neither of the event nor that nothing is owed; the agent owed nothing
/// is answered, the monitor retires, and recovery
/// takes `claude` as unknown, keeping what its ledger owes, all before
/// the lock is released. Once released, the contention retry presents it.
#[test]
fn a_held_event_log_stalls_no_serve_and_the_retry_presents_it() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (repo, authors, state) = runtime.block_on(two_agents_claude_told());
    let claude_dir = crate::agent_store::agents_root(repo.path()).join("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let free = in_turns(&mut turns, |custody| {
        custody.facts(
            repo.path(),
            &state,
            &mut Sources::hosting(Default::default()),
        )
    });
    assert!(free.unknown.is_empty());
    let owed = crate::cli::ledger::load(&claude_dir);
    assert!(
        owed.keys().any(|identity| identity.starts_with("event ")),
        "the ledger owes claude its event while the log is free: {owed:?}"
    );
    let (events, key) = claude_log(repo.path());
    let held = crate::cli::github::log::tests::hold(&[(&events, &key)]);

    let (shutdown, parked) = served_then_retired(repo.path(), state.clone(), &authors)
        .expect("the monitor waited on a held event log");
    assert!(
        matches!(
            shutdown,
            Shutdown::ReadyToRelease(Retired { drained: 2, .. })
        ),
        "{shutdown:?}"
    );
    assert!(
        parked[0].is_empty(),
        "claude is held unanswered while its work is unknown: {parked:?}"
    );
    assert!(!parked[1].is_empty(), "the agent owed nothing is answered");

    let (facts_repo, facts_state) = (repo.path().to_path_buf(), state.clone());
    let observed = crate::cli::github::log::tests::within("recovery", move || {
        let mut turns = Turns::new(facts_repo.clone());
        in_turns(&mut turns, |custody| {
            custody.facts(
                &facts_repo,
                &facts_state,
                &mut Sources::hosting(Default::default()),
            )
        })
    });
    assert_eq!(
        observed.unknown,
        [authors[0].clone()].into(),
        "claude is unknown for the pass"
    );
    assert!(observed.facts.iter().all(|f| f.author != authors[0]));
    assert_eq!(
        crate::cli::ledger::load(&claude_dir),
        owed,
        "the ledger is not told the event was handled"
    );
    let mut recovery =
        crate::cli::recovery::Driver::new(repo.path().to_path_buf(), "/nonexistent".into());
    recovery.reconcile(observed, crate::cli::recovery::unix_now());
    assert!(
        recovery.awaits_a_complete_fold(),
        "recovery waits for a complete fold"
    );

    let (read, first, retried) =
        served_retried_then_retired(repo.path(), state.clone(), &authors, move || held.release());
    assert_eq!(
        first[0],
        Some(Held {
            answered: false,
            unavailable: true
        }),
        "claude's serve is left to the retry"
    );
    assert!(
        first[1].is_none_or(|h| h.answered),
        "the agent owed nothing is answered by the first serve, held or not: {first:?}"
    );
    assert!(
        read[1].contains(r#""t":"verdict""#),
        "and receives its verdict: {read:?}"
    );
    let verdicts: Vec<&str> = read[0]
        .lines()
        .filter(|line| line.contains(r#""t":"verdict""#))
        .collect();
    assert!(
        matches!(verdicts[..], [only] if only.contains("timer:")),
        "claude's one verdict is the retry presenting the event once released: {read:?}"
    );
    assert!(
        retried
            .iter()
            .flatten()
            .all(|h| h.answered && !h.unavailable),
        "and settles it: {retried:?}"
    );
    let complete = in_turns(&mut Turns::new(repo.path().to_path_buf()), |custody| {
        custody.facts(
            repo.path(),
            &state,
            &mut Sources::hosting(Default::default()),
        )
    });
    recovery.reconcile(complete, crate::cli::recovery::unix_now());
    assert!(
        !recovery.awaits_a_complete_fold(),
        "a complete fold settles it"
    );
}

/// Every file directly in `dir`, with its bytes.
fn files_in(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect()
}

/// A leftover old file inbox, with its `inbox/.lock` and its recipient's
/// `messages.writer.lock` held by another thread for the whole test, stalls
/// no serve and is never read: both agents' reports are served without
/// it and the monitor retires before release, and served again once
/// released, the old inbox is byte-for-byte as it was.
#[test]
fn a_held_legacy_inbox_and_message_writer_lock_stall_no_serve_and_leave_the_old_inbox() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (repo, authors, state) = runtime.block_on(two_agents_claude_told());
    let claude = crate::agent_store::agents_root(repo.path()).join("claude");
    let inbox = claude.join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::write(
        inbox.join("500-00000001-legacy.md"),
        "---\nsent: 2026-09-22T10:15:00Z\n---\nLEGACY-INBOX-PAYLOAD\n",
    )
    .unwrap();
    std::fs::write(inbox.join(".seq"), "1").unwrap();
    std::fs::write(inbox.join(".lock"), "").unwrap();
    let before = files_in(&inbox);
    let locks = [
        inbox.join(".lock"),
        claude.join("events").join("messages.writer.lock"),
    ];
    let (held_tx, held) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _locks = locks.map(|lock| crate::agent_store::exclusive_lock(&lock).unwrap());
        held_tx.send(()).unwrap();
        let _ = released.recv();
    });
    held.recv().unwrap();

    let (shutdown, read) = served_then_retired(repo.path(), state.clone(), &authors)
        .expect("the monitor waited on the old inbox's or the message writer's lock");
    assert!(
        matches!(
            shutdown,
            Shutdown::ReadyToRelease(Retired { drained: 2, .. })
        ),
        "{shutdown:?}"
    );
    for (author, read) in authors.iter().zip(&read) {
        assert!(
            read.contains(r#""t":"verdict""#),
            "{author} was served: {read:?}"
        );
        assert!(!read.contains("LEGACY-INBOX-PAYLOAD"), "{read:?}");
    }
    assert_eq!(files_in(&inbox), before, "the old inbox is untouched");

    release.send(()).unwrap();
    holder.join().unwrap();
    let (_, read) = served_then_retired(repo.path(), state, &authors)
        .expect("the monitor served once the locks were free");
    assert!(read.iter().all(|r| !r.contains("LEGACY-INBOX-PAYLOAD")));
    assert_eq!(files_in(&inbox), before, "still untouched");
}

/// A process holding each hosted timer's ingest lease for the whole test
/// makes the loop wait for none of it: a due one-off's and a recurring
/// timer's acceptance stay pending, no take waits on the holder, and both
/// agents' reports are served and the monitor retires, all before
/// release. Once released, the monitor's contention retry and the next
/// deadline accept each exactly once.
#[test]
fn a_held_ingest_lease_stalls_no_serve_and_the_retry_accepts_each_once() {
    use crate::cli::github::log::tests::{hold_leases, lease_waited, within};
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (repo, authors, state) = runtime.block_on(two_agents_claude_told());
    let events = crate::agent_store::agents_root(repo.path()).join("other/events");
    let once = clank_core::agent_config::TimerSource {
        interrupt: false,
        interrupt_message: None,
        name: "once".into(),
        repeat_every: None,
        due_at: "1970-01-01T00:01:40Z".into(),
        content: None,
    };
    let every = clank_core::agent_config::TimerSource {
        name: "every".into(),
        repeat_every: Some("10s".into()),
        ..once.clone()
    };
    let keys = [
        once.source_key(None),
        crate::cli::timer_source::recurrence::Recurrence::parse(&every, None)
            .unwrap()
            .source_key(),
    ];
    let (tx, mut emitted) = tokio::sync::mpsc::unbounded_channel();
    let timers = crate::cli::timer_source::TimerSet::new(
        &[once, every].map(|timer| {
            (
                clank_core::agent_config::WaitEventSource::Timer(timer),
                crate::cli::event_source::SourceOrigin::Config,
            )
        }),
        &events,
        None,
        tx.into(),
    )
    .unwrap();
    let hosted = std::collections::BTreeMap::from([(
        Producer::Agent(authors[1].clone()),
        Hosted {
            timers: Some(timers),
            spec: Vec::new(),
            tasks: Default::default(),
        },
    )]);
    let held = hold_leases(&[(&events, &keys[0]), (&events, &keys[1])]);

    let mut hosted = within("the loop's timers", move || {
        let mut hosted = hosted;
        for host in hosted.values_mut() {
            host.timers.as_mut().unwrap().due();
        }
        hosted
    });
    for key in &keys {
        assert!(
            !lease_waited(&events, key),
            "{key}: the loop waited on the lease's holder"
        );
    }
    assert!(emitted.try_recv().is_err(), "nothing is accepted");
    let recovery =
        || crate::cli::recovery::Driver::new(repo.path().to_path_buf(), "/nonexistent".into());
    assert!(
        unavailable_in(&mut hosted, &mut Vec::new(), &mut recovery()),
        "the acceptances await the contention retry"
    );
    let (shutdown, read) = served_then_retired(repo.path(), state.clone(), &authors)
        .expect("the monitor waited on a held ingest lease");
    assert!(
        matches!(
            shutdown,
            Shutdown::ReadyToRelease(Retired { drained: 2, .. })
        ),
        "{shutdown:?}"
    );
    assert!(
        read[1].contains(r#""t":"verdict""#),
        "the agent owed nothing is served: {read:?}"
    );
    held.release();

    let _runtime = runtime.enter();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let mut retry_and_accept = |hosted: &mut std::collections::BTreeMap<Producer, Hosted>| {
        let leaving = in_clients(&mut Vec::new(), |clients| {
            in_sources(hosted, &mut Vec::new(), |sources| {
                in_turns(&mut turns, |custody| {
                    retry_contended(repo.path(), Some(&state), clients, sources, custody)
                })
            })
        })
        .1;
        assert!(leaving.is_empty());
        for host in hosted.values_mut() {
            host.timers.as_mut().unwrap().due();
        }
        let mut names = Vec::new();
        while let Ok((item, _)) = emitted.try_recv() {
            let WaitItem::TimerEvent { name, .. } = item else {
                panic!("not a timer event: {item:?}")
            };
            names.push(name);
        }
        names.sort();
        names
    };
    assert_eq!(
        retry_and_accept(&mut hosted),
        ["every", "once"],
        "each accepted once"
    );
    assert!(!unavailable_in(
        &mut hosted,
        &mut Vec::new(),
        &mut recovery()
    ));
    assert!(retry_and_accept(&mut hosted).is_empty(), "and never again");
}

/// A waiting client served while its author's log is held is told no
/// item from it and left for the contention retry; served again once the
/// log is free, it is handed the event and settled.
#[test]
fn a_wait_served_while_its_log_is_held_is_left_for_the_retry() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (repo, author, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let state = runtime.block_on(folded(repo.path())).unwrap();
    let (out, mut queued) = tokio::sync::mpsc::channel(CLIENT_QUEUE);
    let mut clients = vec![Client {
        who: Served::Agent {
            author: author.clone(),
        },
        out,
        writer: None,
        holder: Some(Holder {
            tool: clank_core::Tool::Claude,
            session: SESSION.into(),
        }),
        shown: Default::default(),
        conn: 1,
        admitted: Default::default(),
        unavailable: false,
        report: None,
        farewell: None,
        answering: Default::default(),
    }];
    let (events, key) = claude_log(repo.path());
    let held = crate::cli::github::log::tests::hold(&[(&events, &key)]);
    let (path, held_state) = (repo.path().to_path_buf(), state.clone());
    let mut clients = crate::cli::github::log::tests::within("the wait's serve", move || {
        present_to(
            &path,
            &mut clients,
            &held_state,
            None,
            &mut Sources::hosting(Default::default()),
            &mut Reading::afresh(),
            None,
        );
        clients
    });
    assert!(
        clients.len() == 1 && clients[0].unavailable,
        "kept, and left for the retry"
    );
    while let Ok(frame) = queued.try_recv() {
        assert!(
            !frame.contains("timer:"),
            "nothing from the held log: {frame}"
        );
    }
    held.release();
    present_to(
        repo.path(),
        &mut clients,
        &state,
        None,
        &mut Sources::hosting(Default::default()),
        &mut Reading::afresh(),
        None,
    );
    let mut frames = String::new();
    while let Ok(frame) = queued.try_recv() {
        frames.push_str(&frame);
    }
    assert!(frames.contains("timer_event"), "handed once free: {frames}");
    assert!(clients.iter().all(|c| !c.unavailable));
}

/// A process holding an agent's event log while the result of a repeated
/// presentation of its event arrives leaves the agent's custody as it was:
/// the count stands, the presentation in flight is not taken as broken,
/// and its delivery is counted. Once released, the unchanged work goes on
/// being presented, the count going on from there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_event_log_keeps_the_repeat_and_the_presentation_in_flight() {
    let (repo, author, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let presented = |turns: &mut Turns, conn: u64| {
        let g = gathered(repo.path(), &author, &state);
        turns
            .answer(&author, conn, &stop_report(), true, &g)
            .unwrap()
            .presentation()
            .expect("the event is presented")
            .clone()
    };
    let first = presented(&mut turns, 1);
    let g = gathered(repo.path(), &author, &state);
    turns
        .result(
            &author,
            1,
            TurnResult::Delivered {
                presentation: first,
            },
            &g,
        )
        .unwrap();
    let second = presented(&mut turns, 2);
    let count = |turns: &Turns, author: &AgentLabel| {
        turns
            .state(author)
            .and_then(|s| s.repeat.as_ref())
            .map(|r| r.count)
    };
    let counted = count(&turns, &author);
    assert!(counted.is_some(), "a repeat episode stands");

    let (events, key) = claude_log(repo.path());
    let held = crate::cli::github::log::tests::hold(&[(&events, &key)]);
    let (path, held_author, held_state) =
        (repo.path().to_path_buf(), author.clone(), state.clone());
    let (mut turns, standing, committed, after) =
        crate::cli::github::log::tests::within("custody", move || {
            let g = gathered(&path, &held_author, &held_state);
            turns.observed(&held_author, &g);
            let standing = count(&turns, &held_author);
            let broken = turns
                .state(&held_author)
                .is_some_and(|s| s.outstanding_episode_broken);
            let committed = turns
                .result(
                    &held_author,
                    2,
                    TurnResult::Delivered {
                        presentation: second,
                    },
                    &g,
                )
                .unwrap()
                .is_some();
            assert!(!broken, "the presentation in flight is not broken");
            let after = count(&turns, &held_author);
            (turns, standing, committed, after)
        });
    assert_eq!(standing, counted, "the count stands while work is unknown");
    assert!(committed, "the delivery commits");
    assert_eq!(
        after,
        counted.map(|n| n + 1),
        "and is counted: the episode was not broken"
    );
    held.release();

    turns.observed(&author, &gathered(repo.path(), &author, &state));
    assert_eq!(count(&turns, &author), after, "unchanged work keeps it");
    let third = presented(&mut turns, 3);
    let g = gathered(repo.path(), &author, &state);
    turns
        .result(
            &author,
            3,
            TurnResult::Delivered {
                presentation: third,
            },
            &g,
        )
        .unwrap();
    assert_eq!(
        count(&turns, &author),
        after.map(|n| n + 1),
        "and goes on counting once released"
    );
}

/// The first presentation of an event, its result arriving while another
/// process holds the event's log, starts the repeat episode its delivery
/// decided: unknown work is not a change that breaks it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_event_log_keeps_a_first_presentation_in_flight() {
    let (repo, author, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let state = folded(repo.path()).await.unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), &author, &state);
    let first = turns
        .answer(&author, 1, &stop_report(), true, &g)
        .unwrap()
        .presentation()
        .expect("the event is presented")
        .clone();
    assert!(turns.state(&author).unwrap().repeat.is_none());
    let (events, key) = claude_log(repo.path());
    let held = crate::cli::github::log::tests::hold(&[(&events, &key)]);
    let (path, held_author) = (repo.path().to_path_buf(), author.clone());
    let turns = crate::cli::github::log::tests::within("custody", move || {
        let g = gathered(&path, &held_author, &state);
        turns
            .result(
                &held_author,
                1,
                TurnResult::Delivered {
                    presentation: first,
                },
                &g,
            )
            .unwrap();
        turns
    });
    held.release();
    assert_eq!(
        turns
            .state(&author)
            .and_then(|s| s.repeat.as_ref())
            .map(|r| r.count),
        Some(1),
        "the delivery is counted"
    );
}

/// A process holding an agent's event log holds its due recovery attempt
/// at the deadline's gate and at the last look before a send, though a
/// message in a free log is owed beside it. Once released, the unchanged
/// work lets both go ahead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_event_log_holds_a_due_recovery_attempt() {
    use crate::cli::recovery::Gate;
    let (repo, author, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let (events, key) = claude_log(repo.path());
    crate::inbox::deliver(
        repo.path(),
        &author,
        None,
        "2026-11-16T00:00:00Z",
        "a message",
    )
    .unwrap();
    let state = folded(repo.path()).await.unwrap();
    let gates = {
        let (path, author, state) = (repo.path().to_path_buf(), author.clone(), state.clone());
        move || {
            let mut turns = Turns::new(path.clone());
            let (reply, _) = tokio::sync::oneshot::channel();
            let ask = Authorize {
                author: author.clone(),
                attempt: crate::cli::recovery::AttemptRef {
                    session: SESSION.into(),
                    opened_by: "t1".into(),
                    n: 1,
                },
                screen: None,
                transport: crate::cli::recovery::Transport::Typed,
                state: Some(state.clone()),
                reply,
            };
            let last = last_look(
                &path,
                &Clients::new(),
                &Sources::hosting(Default::default()),
                &mut turns,
                &ask,
            )
            .map(|(look, _)| Gate::of(look));
            let due = due_gate(
                &path,
                &Clients::new(),
                &mut turns,
                Some(&state),
                &mut Sources::hosting(Default::default()),
                &author,
                SESSION,
            );
            (last, due)
        }
    };
    assert_eq!(
        gates(),
        (Some(Gate::Go), Gate::Go),
        "free, recovery may act"
    );
    let held = crate::cli::github::log::tests::hold(&[(&events, &key)]);
    let during = gates.clone();
    assert_eq!(
        crate::cli::github::log::tests::within("the gates", during),
        (Some(Gate::Contended), Gate::Contended),
        "held, nothing is decided on part of the work"
    );
    held.release();
    assert_eq!(
        gates(),
        (Some(Gate::Go), Gate::Go),
        "released, it goes ahead"
    );
}

/// A one-off timer in `repo`'s events whose acceptance met its sidecar
/// held elsewhere, with what it emits and the hold.
fn a_held_timer(
    repo: &std::path::Path,
) -> (
    crate::cli::timer_source::TimerSet,
    tokio::sync::mpsc::UnboundedReceiver<(WaitItem, crate::cli::event_source::Durability)>,
    crate::cli::github::log::tests::Held,
) {
    let events = crate::agent_store::agents_root(repo).join("claude/events");
    std::fs::create_dir_all(&events).unwrap();
    let source = clank_core::agent_config::TimerSource {
        interrupt: false,
        interrupt_message: None,
        name: "once".into(),
        repeat_every: None,
        due_at: "1970-01-01T00:00:01Z".into(),
        content: Some("work".into()),
    };
    let key = source.source_key(None);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut timers = crate::cli::timer_source::TimerSet::new(
        &[(
            clank_core::agent_config::WaitEventSource::Timer(source),
            crate::cli::event_source::SourceOrigin::Config,
        )],
        &events,
        None,
        tx.into(),
    )
    .unwrap();
    let held = crate::cli::github::log::tests::hold(&[(&events, &key)]);
    timers.due();
    assert!(timers.awaiting_retry(), "the acceptance met the lock");
    (timers, rx, held)
}

/// The loop's wait for a held sidecar is the kernel's: its waiter sleeps
/// on the holder and wakes the loop on nothing while the lock stays held.
/// Released, it wakes the loop once, and the retry accepts the timer once.
#[tokio::test]
async fn a_held_sidecar_wakes_the_loop_only_on_its_release() {
    let repo = tempfile::tempdir().unwrap();
    let (mut timers, mut rx, held) = a_held_timer(repo.path());
    let path = held.paths()[0].clone();
    let asleep = crate::cli::github::log::tests::blocked(&path);
    let mut releases = Releases::of(repo.path());
    releases.arm().unwrap();
    assert_eq!(releases.watching, [path.clone()].into(), "one waiter");
    let by = std::time::Instant::now() + Duration::from_secs(10);
    while crate::cli::github::log::tests::blocked(&path) == asleep {
        assert!(
            std::time::Instant::now() < by,
            "the waiter sleeps on the holder"
        );
        tokio::task::yield_now().await;
    }
    releases.arm().unwrap();
    assert_eq!(
        releases.watching.len(),
        1,
        "armed once however often looked at"
    );
    assert!(
        releases.rx.try_recv().is_err(),
        "nothing wakes the loop while held"
    );
    assert!(rx.try_recv().is_err(), "nothing accepted while held");

    held.release();
    let released = tokio::time::timeout(Duration::from_secs(10), releases.released())
        .await
        .expect("the release wakes the loop")
        .unwrap();
    assert_eq!(released, [path]);
    assert!(releases.watching.is_empty());
    timers.retry_contended();
    timers.due();
    assert!(
        matches!(
            rx.try_recv().map(|(item, _)| item),
            Ok(WaitItem::TimerEvent { .. })
        ),
        "accepted once released"
    );
    assert!(!timers.awaiting_retry(), "nothing is left to retry");
    releases.arm().unwrap();
    assert!(releases.watching.is_empty(), "and nothing is waited on");
    timers.retry_contended();
    timers.due();
    assert!(rx.try_recv().is_err(), "and accepted only once");
}

/// A release between the loop's take and its waiter's flock is not lost:
/// the waiter finds the lock free and wakes the loop at once.
#[tokio::test]
async fn a_release_before_the_waiter_is_armed_still_wakes_the_loop() {
    let repo = tempfile::tempdir().unwrap();
    let (_timers, _rx, held) = a_held_timer(repo.path());
    let path = held.paths()[0].clone();
    held.release();
    let mut releases = Releases::of(repo.path());
    releases.arm().unwrap();
    let released = tokio::time::timeout(Duration::from_secs(10), releases.released())
        .await
        .expect("the waiter finds it free")
        .unwrap();
    assert_eq!(released, [path]);
}

/// A waiter that cannot start leaves its lock unwatched, not taken for
/// watched: the loop is woken to try again, and gives up with an error
/// after [`WAITER_STARTS`] tries rather than park on it.
#[tokio::test]
async fn a_waiter_that_cannot_start_is_retried_then_ends_the_loop() {
    fn refuse(_: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        Err(std::io::Error::other("no threads"))
    }
    let repo = tempfile::tempdir().unwrap();
    let (_timers, _rx, _held) = a_held_timer(repo.path());
    let mut releases = Releases::spawning(repo.path(), refuse);
    for _ in 1..WAITER_STARTS {
        releases.arm().expect("tried again");
        assert!(releases.watching.is_empty(), "not taken for watched");
        assert!(
            releases.retry_at().is_some(),
            "the loop is woken to try again"
        );
    }
    let refused = releases.arm().expect_err("the loop ends");
    assert!(refused.to_string().contains("release"), "{refused}");
}

/// A waiter that starts on a later try waits as any other.
#[tokio::test]
async fn a_waiter_that_starts_on_a_retry_wakes_the_loop_on_the_release() {
    static REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    fn once(waiter: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        if !REFUSED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("no threads"));
        }
        spawn_waiter(waiter)
    }
    let repo = tempfile::tempdir().unwrap();
    let (_timers, _rx, held) = a_held_timer(repo.path());
    let path = held.paths()[0].clone();
    let mut releases = Releases::spawning(repo.path(), once);
    releases.arm().unwrap();
    assert!(releases.watching.is_empty());
    releases.arm().unwrap();
    assert_eq!(releases.watching, [path.clone()].into());
    assert_eq!(releases.retry_at(), None, "nothing left to retry");
    held.release();
    let released = tokio::time::timeout(Duration::from_secs(10), releases.released())
        .await
        .expect("the release wakes the loop")
        .unwrap();
    assert_eq!(released, [path]);
}

/// Another repo's held lock, found in this process, is not this loop's to
/// wait on.
#[tokio::test]
async fn a_loop_waits_only_on_its_own_repos_locks() {
    let (ours, theirs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_timers, _rx, _held) = a_held_timer(theirs.path());
    let mut releases = Releases::of(ours.path());
    releases.arm().unwrap();
    assert!(releases.watching.is_empty());
}

/// With the agent's state lock free, the first serve ends the outage.
#[test]
fn a_free_state_lock_lets_the_serve_clear_the_notice() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (repo, authors, state) = runtime.block_on(two_agents_claude_told());
    assert!(told(repo.path(), &authors[0]));
    served_then_retired(repo.path(), state, &authors).expect("served");
    assert!(!told(repo.path(), &authors[0]));
}

/// Every inbox event is at-least-once until acked, whichever session it
/// was presented to (I3): a timer event, a command event and a message,
/// presented and delivered to one session and never acked, are still owed
/// and presented to the session bound after it, and each is owed until it
/// is acked.
#[tokio::test]
async fn unacked_inbox_events_outlive_a_rebind_until_each_is_acked() {
    use crate::cli::github::log::{EventLog, Transport as Wal};
    let (repo, author, timer) = timer_repo();
    log_timer_event(repo.path(), &timer);
    let command = clank_core::agent_config::CommandSource {
        interrupt: false,
        interrupt_message: None,
        name: "mail".into(),
        command: vec!["example-mail-watch".into()],
        reply_command: None,
        receipt_command: None,
        glyph: None,
        stop_grace: None,
    };
    crate::agent_store::update_agent_config(repo.path(), &author, |config| {
        config
            .wait_events
            .push(clank_core::agent_config::WaitEventSource::Command(
                command.clone(),
            ));
    })
    .unwrap();
    let events = crate::agent_store::agents_root(repo.path()).join("claude/events");
    EventLog::open(&events, &command.source_key())
        .unwrap()
        .append_inbox(
            Wal::Command,
            Some("mail-1"),
            None,
            None,
            &WaitItem::CommandEvent {
                presentation: None,
                source_cwd: None,
                name: "mail".into(),
                id: "mail-1".into(),
                event: "mail".into(),
                content: "a letter arrived".into(),
                at: None,
                failure: false,
                requires_reply: false,
                reply_route: None,
                selector: None,
            },
        )
        .unwrap();
    crate::inbox::deliver(repo.path(), &author, None, "1", "Rebase please").unwrap();
    let state = folded(repo.path()).await.unwrap();
    let owed = || {
        Sources::hosting(Default::default())
            .owed_now(repo.path(), &state, &author)
            .unwrap()
    };
    let kinds = |items: &[WaitItem]| {
        let mut kinds: Vec<&'static str> = items
            .iter()
            .map(|item| match item {
                WaitItem::TimerEvent { .. } => "timer",
                WaitItem::CommandEvent { .. } => "command",
                WaitItem::Message { .. } => "message",
                other => panic!("only inbox events are owed: {other:?}"),
            })
            .collect();
        kinds.sort();
        kinds
    };
    assert_eq!(kinds(&owed()), ["command", "message", "timer"]);

    let mut turns = Turns::new(repo.path().to_path_buf());
    let present = |turns: &mut Turns, conn: u64, session: &str| {
        let g = Sources::hosting(Default::default()).gather(
            repo.path(),
            Some(&state),
            &author,
            &mut Reading::afresh(),
        );
        let mut report = stop_report();
        if let Report::TurnEnd { stop, .. } = &mut report {
            stop.session = clank_core::SessionId::parse(session).unwrap();
        }
        let frame = turns.answer(&author, conn, &report, true, &g).unwrap();
        let presentation = frame.presentation().expect("presented").clone();
        let carried = turns
            .state(&author)
            .unwrap()
            .outstanding
            .as_ref()
            .unwrap()
            .identities
            .len();
        let commit = turns
            .result(&author, conn, TurnResult::Delivered { presentation }, &g)
            .unwrap()
            .expect("the delivery commits");
        (carried, commit)
    };
    let (carried, commit) = present(&mut turns, 1, SESSION);
    assert_eq!(carried, 3, "all three are presented to the first session");
    commit.run(repo.path()).await;

    const REBOUND: &str = "session-rebound";
    crate::agent_store::bind_session_to_agent(
        repo.path(),
        &author,
        clank_core::Tool::Claude,
        &clank_core::SessionId::parse(REBOUND).unwrap(),
    )
    .unwrap();
    assert_eq!(
        kinds(&owed()),
        ["command", "message", "timer"],
        "the rebind drops none of them"
    );
    let (carried, commit) = present(&mut turns, 2, REBOUND);
    assert_eq!(carried, 3, "all three are presented to the rebound session");
    commit.run(repo.path()).await;

    let mut left = owed();
    while let Some(item) = left.pop() {
        let presented = item.presentation().expect("an inbox event acks").clone();
        crate::cli::events::ack_members(
            repo.path(),
            &[crate::cli::github::timeline::MemberKey {
                agent: crate::cli::watch_store::Producer::Agent(author.clone()),
                source: presented.source,
                seq: presented.seq,
                ident: presented.ident,
            }],
        )
        .unwrap();
        let after = owed();
        assert_eq!(after.len(), left.len(), "each is owed until it is acked");
        left = after;
    }
}
