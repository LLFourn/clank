use super::*;
use crate::cli::turn_wire::WireVerdict;
use clank_core::turn_policy::{AttendRequest, TurnEndReport, TurnPlace};

/// A check-in falling due for an agent unbound since it was armed is
/// retired with the binding, not left due: a deadline already passed would
/// wake the monitor's loop again at once, for ever.
#[test]
fn unbinding_an_attended_agent_removes_its_due_timer() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    attend_name(&mut turns, "claude", "session-one", &g);
    let due = turns.next_deadline().expect("armed");
    crate::agent_store::release_binding(repo.path(), &author, &sid("session-one")).unwrap();
    let unbound = gathered(repo.path(), "claude", &[]).at(due);
    turns.fall_due(&author, &unbound);
    assert_eq!(
        turns.next_deadline(),
        None,
        "an unbound agent must not keep an already-due timer spinning"
    );
}

const SUBAGENT: &str = "capture-probe sleeper";
const MINUTE: Ms = 60_000;

fn label(name: &str) -> AgentLabel {
    AgentLabel::parse(name).unwrap()
}

fn sid(s: &str) -> SessionId {
    SessionId::parse(s).unwrap()
}

/// A repo whose master `name` runs `tool`, bound to `session`, auto on.
fn repo_with(name: &str, tool: Tool, session: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    roster(dir.path(), name, tool, session);
    dir
}

fn roster(repo: &Path, name: &str, tool: Tool, session: &str) {
    let author = label(name);
    crate::cli::agent::add_repo_roster_agent(
        repo,
        &author,
        crate::cli::teams_config::AgentDescription {
            tool,
            launch: None,
            initial_prompt: None,
        },
        crate::cli::teams_config::RosterRole::Commit,
    )
    .unwrap();
    crate::cli::agent::set_repo_master(repo, &author).unwrap();
    crate::agent_store::bind_session_to_agent(repo, &author, tool, &sid(session)).unwrap();
    crate::agent_store::set_auto_mode(repo, &author, AutoMode::On).unwrap();
}

fn message(handle: &str) -> clank_core::wait::WaitItem {
    clank_core::wait::WaitItem::Message {
        presentation: None,
        requires_reply: false,
        reply_route: None,
        handle: handle.into(),
        from: None,
        repo: None,
        subject: "Rebase please".into(),
        body: "onto master".into(),
        selector: Some(format!("messages@{handle}")),
    }
}

fn gathered(repo: &Path, who: &str, owed: &[clank_core::wait::WaitItem]) -> Gathered {
    Gathered::of(repo, &label(who), Some((owed, None)))
}

/// A hook time later than every one handed out before it.
fn later() -> Option<clank_core::turn_policy::Ms> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000_000);
    Some(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

fn stop(tool: Tool, session: &str, position: Option<u64>) -> Report {
    Report::TurnEnd {
        stop: TurnEndReport {
            tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
            hook_started: later(),
            tool,
            session: sid(session),
            place: TurnPlace {
                turn: position.map(|p| format!("turn-{p}")),
                position,
                human_turn: false,
                read_to: None,
            },
            capped: false,
        },
        deadline: u64::MAX,
        questions: Vec::new(),
    }
}

fn attend_name(turns: &mut Turns, who: &str, session: &str, g: &Gathered) -> String {
    turns
        .attend(
            &label(who),
            AttendRequest::Declare {
                session: sid(session),
                name: SUBAGENT.into(),
                desc: None,
                expect: 10 * MINUTE,
            },
            g,
        )
        .unwrap()
}

fn silent(why: SilentReason) -> WireVerdict {
    WireVerdict::Silent { why }
}

/// A declaration is in force the moment it is made, for every tool: the
/// whole path through the monitor's custody, persisted beside the agent
/// and shown in its projection. Nothing waits for a Stop to prove it.
#[test]
fn a_declaration_is_in_force_at_once_and_shown() {
    for tool in [Tool::Claude, Tool::Codex, Tool::OpenCode] {
        let repo = repo_with("agent", tool, "session-one");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let g = gathered(repo.path(), "agent", &[]);
        let said = attend_name(&mut turns, "agent", "session-one", &g);
        let ends = match tool {
            Tool::Claude => {
                "until your harness stops listing the task with that exact description and any \
                 background work it left running"
            }
            _ => "until you clear it with `clank attend --clear` once your harness reports it",
        };
        assert!(said.contains(ends), "{tool:?}: {said}");
        assert!(!said.contains("next turn"), "{said}");
        assert!(said.contains("after 10m"), "{said}");
        assert!(!said.contains("listed"), "{said}");
        let shown = turns.projection(&label("agent"), &g).attended;
        let [shown] = shown.as_slice() else {
            panic!("one entry: {shown:?}");
        };
        assert!(shown.declared, "{shown:?}");
        assert_eq!(shown.unqualified, None, "{tool:?}: it covers its work now");
        assert_eq!(shown.task, SUBAGENT);
        assert_eq!(
            turns.recovery_quiet(&label("agent"), &g),
            Some(Quiet::Attending),
            "{tool:?}"
        );
        assert!(
            super::stored_record(&crate::agent_store::agents_root(repo.path()).join("agent"))
                .is_some(),
            "the monitor keeps it beside the agent"
        );
    }
}

/// A declaration Claude's listing never matches is reported once, in the
/// text of the wake that Stop already carries.
#[test]
fn a_declaration_notice_rides_the_stops_presentation() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let listed = || match stop(Tool::Claude, "session-one", None) {
        Report::TurnEnd {
            stop,
            deadline,
            questions,
        } => Report::TurnEnd {
            stop: TurnEndReport {
                tasks: clank_core::turn_policy::TaskSnapshot::Known(vec![
                    clank_core::BackgroundTask::from(serde_json::json!({"id": "a1",
                        "type": "subagent", "status": "running", "description": "sleeper"})),
                ]),
                ..stop
            },
            deadline,
            questions,
        },
        other => other,
    };
    let quiet = gathered(repo.path(), "claude", &[]);
    attend_name(&mut turns, "claude", "session-one", &quiet);
    let frame = turns.answer(&author, 1, &listed(), true, &quiet).unwrap();
    assert_eq!(frame.verdict, WireVerdict::Park, "one listing may miss");
    let owed = [message("7")];
    let g = gathered(repo.path(), "claude", &owed);
    let frame = turns.answer(&author, 2, &listed(), true, &g).unwrap();
    assert!(frame.presentation().is_some(), "{frame:?}");
    let text = frame.rendered.expect("rendered");
    assert!(text.contains("message: 7"), "{text}");
    assert!(text.contains("matched no background task"), "{text}");
    assert!(text.contains("subagent \"sleeper\" (a1)"), "{text}");
    assert!(turns.projection(&author, &g).attended.is_empty());
}

/// A restarted monitor keeps the declaration in force with its original
/// deadline.
#[test]
fn a_restart_keeps_the_declaration_and_its_deadline() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    attend_name(&mut turns, "claude", "session-one", &g);
    let due = turns.next_deadline().expect("a check-in is owed");

    let mut back = Turns::new(repo.path().to_path_buf());
    assert_eq!(back.recovery_quiet(&author, &g), Some(Quiet::Attending));
    assert_eq!(back.next_deadline(), Some(due));
}

/// With nothing attended a Stop is the owed-work decision alone, for
/// every tool: no notice about background work, because none is read.
#[test]
fn a_stop_with_nothing_attended_carries_no_notice() {
    for tool in [Tool::Claude, Tool::Codex, Tool::OpenCode] {
        let repo = repo_with("agent", tool, "session-one");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let g = gathered(repo.path(), "agent", &[]);
        let frame = turns
            .answer(
                &label("agent"),
                1,
                &stop(tool, "session-one", None),
                true,
                &g,
            )
            .unwrap();
        assert_eq!(frame.verdict, WireVerdict::Park, "{tool:?}");
        assert_eq!(frame.rendered, None, "{tool:?}");
    }
}

/// A `clank run`'s registration: this test's own process, which is alive,
/// or the same pid under another birth, which is a reused pid and so a
/// gone run.
fn run_request(
    session: &str,
    desc: &str,
    proof: clank_core::turn_policy::ShellProof,
) -> AttendRequest {
    AttendRequest::Run {
        session: sid(session),
        proof,
        desc: desc.into(),
        expect: 10 * MINUTE,
    }
}

fn this_process() -> clank_core::turn_policy::ShellProof {
    let pid = std::process::id() as i32;
    shell_proof(
        pid,
        &crate::proc_identity::token_for(pid).expect("our own token"),
    )
}

fn reborn() -> clank_core::turn_policy::ShellProof {
    let pid = std::process::id() as i32;
    shell_proof(
        pid,
        &crate::proc_identity::ProcToken::MacStart { sec: 1, usec: 1 },
    )
}

/// Every file under `who`'s agent directory with its bytes, its state
/// without its turn record: whatever a run's end could have written
/// anywhere for the agent.
fn written_for(repo: &Path, who: &str) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.file_name() == Some(std::ffi::OsStr::new("state.json")) {
                let mut doc: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                if let Some(bound) = doc.get_mut("bound").and_then(|b| b.as_object_mut()) {
                    bound.remove("turn");
                }
                out.insert(path.clone(), doc.to_string().into_bytes());
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = Default::default();
    walk(&crate::agent_store::agents_root(repo).join(who), &mut out);
    out
}

/// What a Stop of `session` with nothing owed is answered: no wake.
fn nothing_presented(turns: &mut Turns, who: &str, session: &str, g: &Gathered) {
    let frame = turns
        .answer(&label(who), 9, &stop(Tool::Claude, session, None), true, g)
        .unwrap();
    assert_eq!(frame.presentation(), None, "{frame:?}");
    assert_eq!(frame.rendered, None, "{frame:?}");
}

/// A run in flight keeps the agent attending; once its registered process
/// is gone (a reused pid here) its attendance ends and nothing else
/// happens: nothing is written for the agent, nothing is owed or shown,
/// and no Stop is woken for it, however often it is looked at again.
#[test]
fn a_gone_run_ends_its_attendance_and_nothing_else() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    turns
        .attend(
            &author,
            run_request("session-one", "live run", this_process()),
            &g,
        )
        .unwrap();
    turns
        .attend(
            &author,
            run_request("session-one", "test run", reborn()),
            &g,
        )
        .unwrap();
    let before = written_for(repo.path(), "claude");
    assert!(turns.end_gone_runs(&author, &g));
    let shown = turns.projection(&author, &g).attended;
    assert_eq!(
        shown.iter().map(|a| a.task.as_str()).collect::<Vec<_>>(),
        ["live run"],
        "the live run still attends"
    );
    assert!(!turns.end_gone_runs(&author, &g), "ended once");
    assert!(
        !Turns::new(repo.path().to_path_buf()).end_gone_runs(&author, &g),
        "and a restart finds it ended"
    );
    assert_eq!(written_for(repo.path(), "claude"), before);
    assert!(crate::inbox::pending(repo.path(), &author).is_empty());
    nothing_presented(&mut turns, "claude", "session-one", &g);
}

/// A monitor that restarts after a run ended, with the run still in its
/// saved state, retires it; a crash before that retirement was saved
/// retires it again. Neither writes anything else.
#[test]
fn a_restart_retires_a_run_that_ended_unwatched() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let g = gathered(repo.path(), "claude", &[]);
    Turns::new(repo.path().to_path_buf())
        .attend(
            &author,
            run_request("session-one", "test run", reborn()),
            &g,
        )
        .unwrap();
    let saved = crate::agent_store::state::path(
        &crate::agent_store::agents_root(repo.path()).join("claude"),
    );
    let stale = std::fs::read(&saved).unwrap();
    let before = written_for(repo.path(), "claude");

    assert!(Turns::new(repo.path().to_path_buf()).end_gone_runs(&author, &g));
    std::fs::write(&saved, &stale).unwrap();
    assert!(Turns::new(repo.path().to_path_buf()).end_gone_runs(&author, &g));
    let mut back = Turns::new(repo.path().to_path_buf());
    assert!(!back.end_gone_runs(&author, &g));
    assert!(back.projection(&author, &g).attended.is_empty());
    assert_eq!(written_for(repo.path(), "claude"), before);
    nothing_presented(&mut back, "claude", "session-one", &g);
}

/// Killing the command ends the run like any other end.
#[test]
fn a_killed_run_ends_like_any_other() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let token = crate::proc_identity::token_for(pid).expect("the child's token");
    turns
        .attend(
            &author,
            run_request("session-one", "server", shell_proof(pid, &token)),
            &g,
        )
        .unwrap();
    let before = written_for(repo.path(), "claude");
    assert!(!turns.end_gone_runs(&author, &g), "still running");
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(turns.end_gone_runs(&author, &g));
    assert!(!turns.end_gone_runs(&author, &g));
    assert!(turns.projection(&author, &g).attended.is_empty());
    assert_eq!(written_for(repo.path(), "claude"), before);
    nothing_presented(&mut turns, "claude", "session-one", &g);
}

/// What an older clank left for runs that ended, around live messages:
/// `run_ended` rows in the message log, acked by identity, by bare
/// sequence and not at all, the newest of them the log's last sequence; a
/// presentation in flight, a repeat and a receipt naming one; and a ledger
/// that owes one. It all loads. Only the messages are owed, shown,
/// presented or kept owed, and a new message is numbered past every old
/// row, so no stale ack covers it.
#[test]
fn old_run_ended_bytes_load_and_are_never_owed_shown_or_presented() {
    use crate::cli::github::log::EventLog;
    const SESSION: &str = "00000000-0000-4000-8000-000000000001";
    const BEFORE: &str = "event messages@1 k:message#claude/24b0857ddad36a442fff4ff8";
    const AFTER: &str = "event messages@4 k:message#claude/e4cf31a918253b5123e28b82";
    let repo = repo_with("claude", Tool::Claude, SESSION);
    let author = label("claude");
    let dir = crate::agent_store::agents_root(repo.path()).join("claude");
    std::fs::create_dir_all(dir.join("events")).unwrap();
    std::fs::write(
        dir.join("events/messages.jsonl"),
        include_str!("../../tests/fixtures/formats/events-run-ended.jsonl"),
    )
    .unwrap();
    super::place_stored(
        &dir,
        include_str!("../../tests/fixtures/formats/turn-run-ended-owed.json"),
    );
    let ledger: serde_json::Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/formats/ledger-run-ended.json"
    ))
    .unwrap();
    let delivered: serde_json::Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/formats/delivered-run-ended.json"
    ))
    .unwrap();
    let permit = crate::upgrade::writing().unwrap();
    crate::agent_store::state::transact(&dir, &permit, |txn| {
        txn.keep(crate::agent_store::state::Kept::Ledger, Some(&ledger))?;
        txn.patch(
            &sid(SESSION),
            crate::agent_store::state::Bound::Delivered,
            Some(&delivered["delivered"]),
        )
    })
    .unwrap();
    let events = dir.join("events");

    let loaded = EventLog::open(&events, crate::inbox::MESSAGES_SOURCE)
        .unwrap()
        .load();
    assert!(!loaded.log_quarantined);
    assert_eq!(loaded.foreign, 0, "no newer clank wrote them");
    let read = EventLog::open(&events, crate::inbox::MESSAGES_SOURCE)
        .unwrap()
        .read_rows()
        .unwrap()
        .expect("readable");
    assert_eq!(read.foreign, 0);
    assert_eq!(
        read.rows.iter().map(|r| r.seq).collect::<Vec<_>>(),
        [1, 4],
        "the timeline's rows are the messages alone"
    );

    let owed = crate::inbox::pending(repo.path(), &author);
    let subjects = |owed: &[clank_core::wait::WaitItem]| -> Vec<String> {
        owed.iter()
            .map(|item| match item {
                clank_core::wait::WaitItem::Message { subject, .. } => subject.clone(),
                other => panic!("only messages are owed: {other:?}"),
            })
            .collect()
    };
    assert_eq!(subjects(&owed), ["before the runs", "after the runs"]);

    let g = gathered(repo.path(), "claude", &owed);
    let mut turns = Turns::new(repo.path().to_path_buf());
    let frame = turns
        .answer(&author, 1, &stop(Tool::Claude, SESSION, None), true, &g)
        .unwrap();
    assert!(frame.presentation().is_some(), "{frame:?}");
    let carried = &turns
        .state(&author)
        .unwrap()
        .outstanding
        .as_ref()
        .unwrap()
        .identities;
    assert_eq!(carried, &[BEFORE, AFTER]);
    let text = frame.rendered.unwrap();
    for run in [
        "run_ended",
        "run ended",
        "binsec core",
        "test run",
        "server",
        "build",
    ] {
        assert!(!text.contains(run), "{run}: {text}");
    }
    assert!(
        text.contains("before the runs") && text.contains("after the runs"),
        "{text}"
    );

    let admitted: Vec<_> = owed
        .iter()
        .zip([BEFORE, AFTER])
        .map(|(item, identity)| crate::cli::ledger::Admission {
            identity: identity.into(),
            item: item.clone(),
            standing: crate::cli::wait::Standing::Owed,
            pausable: false,
            arrived: None,
        })
        .collect();
    let ledger = crate::cli::ledger::fold_stored(
        &dir,
        &admitted,
        &crate::cli::ledger::Evidence {
            delivered: crate::cli::presentation::delivered_to(&dir, SESSION),
            in_flight: None,
        },
        &Default::default(),
        1794310000,
    );
    assert_eq!(
        ledger
            .entries
            .iter()
            .map(|e| e.identity.as_str())
            .collect::<Vec<_>>(),
        [BEFORE, AFTER]
    );
    assert_eq!(
        crate::cli::ledger::load(&dir)
            .into_keys()
            .collect::<Vec<_>>(),
        [BEFORE, AFTER],
        "and the stored ledger no longer owes the run"
    );

    crate::inbox::deliver(
        repo.path(),
        &author,
        None,
        "2026-11-12T00:00:00Z",
        "a new one",
    )
    .unwrap();
    let owed = crate::inbox::pending(repo.path(), &author);
    assert_eq!(
        subjects(&owed),
        ["before the runs", "after the runs", "a new one"]
    );
    assert_eq!(owed[2].presentation().unwrap().seq, 7);
}

/// The drive gate as the monitor holds it: auto off is a silence, an
/// unresolvable role is a stated failure that arms nothing, and auto off
/// outranks it.
#[test]
fn the_drive_gate_answers_before_anything_is_presented() {
    let repo = repo_with("codex", Tool::Codex, "sess-gate");
    let author = label("codex");
    let report = stop(Tool::Codex, "sess-gate", None);
    let mut turns = Turns::new(repo.path().to_path_buf());
    let owed = [message("1")];

    crate::agent_store::set_auto_mode(repo.path(), &author, AutoMode::Off).unwrap();
    let frame = turns
        .answer(
            &author,
            1,
            &report,
            true,
            &gathered(repo.path(), "codex", &owed),
        )
        .unwrap();
    assert_eq!(frame.verdict, silent(SilentReason::AutoOff));

    // No master: the roster cannot say who this is.
    std::fs::write(
        repo.path().join(".clank/config.json"),
        r#"{"agents":{"codex":{"tool":"codex","role":"commit"}}}"#,
    )
    .unwrap();
    let frame = turns
        .answer(
            &author,
            2,
            &report,
            true,
            &gathered(repo.path(), "codex", &owed),
        )
        .unwrap();
    assert_eq!(
        frame.verdict,
        silent(SilentReason::AutoOff),
        "auto off outranks it"
    );

    crate::agent_store::set_auto_mode(repo.path(), &author, AutoMode::On).unwrap();
    let frame = turns
        .answer(
            &author,
            3,
            &report,
            true,
            &gathered(repo.path(), "codex", &owed),
        )
        .unwrap();
    let WireVerdict::Diagnostic { message } = frame.verdict else {
        panic!("{frame:?}");
    };
    assert!(message.contains("role"), "names the failure: {message}");
    assert!(
        message.contains("arming no wait"),
        "says what it did not do: {message}"
    );
}

/// Owed work is presented once, rendered by the monitor for the agent's
/// role, with nothing added about background work.
#[test]
fn owed_work_is_presented_with_the_text_the_hook_frames() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let owed = [message("7")];
    let g = gathered(repo.path(), "claude", &owed);
    let frame = turns
        .answer(
            &author,
            1,
            &stop(Tool::Claude, "session-one", None),
            true,
            &g,
        )
        .unwrap();
    assert!(frame.presentation().is_some(), "{frame:?}");
    let text = frame.rendered.expect("rendered");
    assert!(
        text.starts_with("Clank: work for `claude` (master)"),
        "{text}"
    );
    assert!(text.contains("message: 7"), "{text}");
    assert!(!text.contains("clank attend"), "{text}");

    let parked = turns
        .answer(
            &author,
            2,
            &stop(Tool::Claude, "session-one", None),
            true,
            &g,
        )
        .unwrap();
    assert_eq!(
        parked.verdict,
        WireVerdict::Park,
        "the same work in flight to another hook is not handed out twice"
    );
}

/// Repeated deliveries are counted by delivery, each against the Stop it
/// came from: the same Stop seen again is not counted, a failed emit
/// counts nothing, and the fourth escalates with each item's duty.
#[test]
fn repeated_delivery_is_counted_by_delivery_and_escalates_with_its_duties() {
    let repo = repo_with("codex", Tool::Codex, "sess-repeat");
    let author = label("codex");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let owed = [message("9")];
    let g = gathered(repo.path(), "codex", &owed);
    let mut conn = 0;
    let mut deliver = |turns: &mut Turns, position: u64, ok: bool| {
        conn += 1;
        let frame = turns
            .answer(
                &author,
                conn,
                &stop(Tool::Codex, "sess-repeat", Some(position)),
                true,
                &g,
            )
            .unwrap();
        let presentation = frame.presentation().expect("delivered").clone();
        let result = match ok {
            true => TurnResult::Delivered { presentation },
            false => TurnResult::EmitFailed {
                presentation,
                why: "broken pipe".into(),
            },
        };
        turns.result(&author, conn, result, &g).unwrap();
        frame.rendered.unwrap()
    };
    let count = |turns: &Turns| {
        turns
            .state(&author)
            .and_then(|s| s.repeat.as_ref())
            .map(|r| r.count)
    };
    for n in 1..=3 {
        let text = deliver(&mut turns, n, true);
        assert!(!text.contains("times unchanged"), "{text}");
        assert_eq!(count(&turns), Some(n as u32));
    }
    deliver(&mut turns, 3, true);
    assert_eq!(count(&turns), Some(3), "the same Stop, seen again");
    deliver(&mut turns, 4, false);
    assert_eq!(
        count(&turns),
        Some(3),
        "a continuation that never reached the agent"
    );
    let text = deliver(&mut turns, 5, true);
    assert!(text.contains("4 times unchanged"), "{text}");
    assert!(text.contains("`clank events ack messages@9`"), "{text}");
    let repeated = turns.projection(&author, &g).repeated;
    assert_eq!(repeated, Some(4));
}

/// The text an escalated wake hands `who`: four deliveries of `owed`,
/// each from a new Stop.
fn escalated(repo: &Path, who: &str, session: &str, owed: &[clank_core::wait::WaitItem]) -> String {
    let author = label(who);
    let mut turns = Turns::new(repo.to_path_buf());
    let g = gathered(repo, who, owed);
    let mut text = String::new();
    for position in 1..=clank_core::turn_policy::ESCALATE_AT as u64 {
        let frame = turns
            .answer(
                &author,
                position,
                &stop(Tool::Codex, session, Some(position)),
                true,
                &g,
            )
            .unwrap();
        let presentation = frame.presentation().expect("delivered").clone();
        turns
            .result(
                &author,
                position,
                TurnResult::Delivered { presentation },
                &g,
            )
            .unwrap();
        text = frame.rendered.unwrap();
    }
    assert!(text.contains("times unchanged"), "{text}");
    text
}

/// Only the master raises blocks (I7), so no other role's wake offers
/// `clank block ask`: a reviewer's need for a person goes in its verdict,
/// and a standby agent tells the master.
#[test]
fn only_the_masters_escalated_wake_offers_a_block() {
    let repo = repo_with("boss", Tool::Codex, "sess-boss");
    for (who, role, session) in [
        (
            "rev",
            crate::cli::teams_config::RosterRole::Commit,
            "sess-rev",
        ),
        (
            "idle",
            crate::cli::teams_config::RosterRole::Standby,
            "sess-idle",
        ),
    ] {
        crate::cli::agent::add_repo_roster_agent(
            repo.path(),
            &label(who),
            crate::cli::teams_config::AgentDescription {
                tool: Tool::Codex,
                launch: None,
                initial_prompt: None,
            },
            role,
        )
        .unwrap();
        crate::agent_store::bind_session_to_agent(
            repo.path(),
            &label(who),
            Tool::Codex,
            &sid(session),
        )
        .unwrap();
        crate::agent_store::set_auto_mode(repo.path(), &label(who), AutoMode::On).unwrap();
    }
    let review = clank_core::wait::WaitItem::Reviewer {
        plan: crate::lifecycle::PlanKey::parse("p").unwrap(),
        sha: crate::lifecycle::CommitSha::parse("f6feba2316851a36e3c6f4b0f7f0ad0b8c8ddb5d")
            .unwrap(),
        feedback_path: ".clank/feedback/p.md".into(),
    };

    let reviewer = escalated(repo.path(), "rev", "sess-rev", &[review, message("3")]);
    assert!(
        reviewer.starts_with("Clank: work for `rev` (reviewer)"),
        "{reviewer}"
    );
    assert!(!reviewer.contains("block ask"), "{reviewer}");
    assert!(reviewer.contains("Write REQUEST_CHANGES"), "{reviewer}");

    let standby = escalated(repo.path(), "idle", "sess-idle", &[message("4")]);
    assert!(
        standby.starts_with("Clank: work for `idle` (standby)"),
        "{standby}"
    );
    assert!(!standby.contains("block ask"), "{standby}");
    assert!(!standby.contains("REQUEST_CHANGES"), "{standby}");
    assert!(standby.contains("`clank send --master"), "{standby}");
}

/// The projection shows a count only once it escalates.
#[test]
fn a_count_below_the_threshold_is_not_shown() {
    let repo = repo_with("codex", Tool::Codex, "sess-below");
    let author = label("codex");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "codex", &[message("1")]);
    let frame = turns
        .answer(&author, 1, &stop(Tool::Codex, "sess-below", None), true, &g)
        .unwrap();
    let presentation = frame.presentation().unwrap().clone();
    turns
        .result(&author, 1, TurnResult::Delivered { presentation }, &g)
        .unwrap();
    assert_eq!(turns.projection(&author, &g).repeated, None);
}

/// Only the connection that carried a presentation can answer for it.
/// A result from any other connection — an older hook's, a client's —
/// commits nothing, and the carrier's own result still commits once.
#[test]
fn a_result_from_another_connection_is_not_credited() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[message("1")]);
    let frame = turns
        .answer(
            &author,
            10,
            &stop(Tool::Claude, "session-one", None),
            true,
            &g,
        )
        .unwrap();
    let presentation = frame.presentation().unwrap().clone();
    assert_eq!(turns.carrier(10), Some(&author));
    assert_eq!(turns.carrier(11), None);
    assert!(
        turns
            .result(
                &author,
                11,
                TurnResult::Delivered {
                    presentation: presentation.clone()
                },
                &g
            )
            .is_err()
    );
    assert_eq!(turns.carrier(10), Some(&author), "still in flight");
    assert!(
        turns
            .result(
                &author,
                10,
                TurnResult::Delivered {
                    presentation: presentation.clone()
                },
                &g
            )
            .unwrap()
            .is_some(),
        "the carrier's result commits"
    );
    assert!(
        turns
            .result(&author, 10, TurnResult::Delivered { presentation }, &g)
            .is_err(),
        "and only once"
    );
}

/// A carrier that closes without a result failed, terminally: the work
/// stays owed and is presented fresh, and a late result for the failed
/// presentation commits nothing.
#[test]
fn a_closed_carrier_fails_its_presentation_and_the_work_is_presented_fresh() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[message("1")]);
    let report = stop(Tool::Claude, "session-one", None);
    let first = turns.answer(&author, 1, &report, true, &g).unwrap();
    let failed = first.presentation().unwrap().clone();
    turns.closed(&author, 1, &g);
    assert_eq!(turns.carrier(1), None);
    let again = turns.answer(&author, 2, &report, true, &g).unwrap();
    assert_ne!(again.presentation(), Some(&failed), "presented fresh");
    assert!(
        turns
            .result(
                &author,
                1,
                TurnResult::Delivered {
                    presentation: failed
                },
                &g
            )
            .is_err()
    );
}

/// A check-in needs no route into the agent's pane, for any harness whose
/// hook parks. With no waiter at its deadline nothing presents it: it is
/// shown owed, holds nothing off recovery, and the next park is handed it
/// with its renewal recipe.
#[test]
fn a_check_in_with_no_waiter_waits_for_the_next_park() {
    for tool in [Tool::Claude, Tool::Codex, Tool::OpenCode] {
        let repo = repo_with("agent", tool, "session-one");
        let author = label("agent");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let g = gathered(repo.path(), "agent", &[]);
        attend_name(&mut turns, "agent", "session-one", &g);
        let report = stop(tool, "session-one", None);
        let frame = turns.answer(&author, 1, &report, true, &g).unwrap();
        assert_eq!(frame.verdict, WireVerdict::Park, "{tool:?}");
        turns.lost(&author, 1, &g);
        let due = turns.next_deadline().expect("armed");
        let at_due = gathered(repo.path(), "agent", &[]).at(due);
        turns.fall_due(&author, &at_due);
        let shown = turns.projection(&author, &at_due).attended;
        assert_eq!(
            shown.first().and_then(|a| a.check_in.as_deref()),
            Some("check-in due"),
            "{tool:?}"
        );
        assert_eq!(turns.recovery_quiet(&author, &at_due), None, "{tool:?}");
        assert_eq!(turns.next_deadline(), None, "{tool:?}: not due again");
        let next = turns.answer(&author, 2, &report, true, &at_due).unwrap();
        assert!(next.presentation().is_some(), "{tool:?}: {next:?}");
        let text = next.rendered.unwrap_or_default();
        assert!(text.starts_with("Check-in: "), "{tool:?}: {text}");
        assert!(
            text.contains(&format!("clank attend '{SUBAGENT}' --expect 20m")),
            "{tool:?}: {text}"
        );
    }
}

/// Claude's compaction is stepped as a park. After an idle compaction its
/// report still reads the record the Stop saw, so it carries the check-in
/// owed; after a person started a turn the record has grown past that
/// Stop, so it carries nothing and the check-in waits, owed, for the next
/// Stop.
#[test]
fn a_compaction_carries_a_check_in_only_while_the_stop_still_holds() {
    for (case, grown) in [("idle compaction", 0), ("a person's turn", 512)] {
        let repo = repo_with("claude", Tool::Claude, "session-one");
        let author = label("claude");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let g = gathered(repo.path(), "claude", &[]);
        attend_name(&mut turns, "claude", "session-one", &g);
        let at = |len: u64| TurnEndReport {
            tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
            hook_started: later(),
            tool: Tool::Claude,
            session: sid("session-one"),
            place: TurnPlace {
                turn: None,
                position: None,
                human_turn: false,
                read_to: Some(clank_core::turn_policy::ReadTo { file: 7, len }),
            },
            capped: false,
        };
        let stopped = Report::TurnEnd {
            stop: at(1000),
            deadline: u64::MAX,
            questions: Vec::new(),
        };
        let frame = turns.answer(&author, 1, &stopped, true, &g).unwrap();
        assert_eq!(frame.verdict, WireVerdict::Park, "{case}");
        turns.lost(&author, 1, &g);
        let due = turns.next_deadline().expect("armed");
        let at_due = gathered(repo.path(), "claude", &[]).at(due);
        let compacted = Report::Compacted {
            stop: at(1000 + grown),
            deadline: u64::MAX,
        };
        let frame = turns.answer(&author, 2, &compacted, true, &at_due).unwrap();
        let shown = turns.projection(&author, &at_due).attended;
        match grown {
            0 => {
                assert!(frame.presentation().is_some(), "{case}: {frame:?}");
                assert!(
                    frame.rendered.unwrap_or_default().starts_with("Check-in: "),
                    "{case}"
                );
            }
            _ => {
                assert_eq!(frame.verdict, WireVerdict::Park, "{case}");
                assert_eq!(shown[0].check_in.as_deref(), Some("check-in due"), "{case}");
                let next = turns
                    .answer(
                        &author,
                        3,
                        &Report::TurnEnd {
                            stop: at(1000 + grown + 64),
                            deadline: u64::MAX,
                            questions: Vec::new(),
                        },
                        true,
                        &at_due,
                    )
                    .unwrap();
                assert!(
                    next.presentation().is_some(),
                    "{case}: the next Stop delivers it"
                );
            }
        }
    }
}

/// A compaction that could read no record is no evidence the agent is
/// still at its Stop, which read none either: it carries nothing and the
/// check-in stays owed. The Stop's own report, re-served as its park at
/// the deadline with nothing placed (as OpenCode's is), is the report its
/// park holds, and is handed it.
#[test]
fn an_unplaced_park_carries_a_check_in_only_as_the_stops_own_report() {
    for (case, tool) in [
        ("compaction", Tool::Claude),
        ("re-served park", Tool::OpenCode),
    ] {
        let repo = repo_with("agent", tool, "session-one");
        let author = label("agent");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let g = gathered(repo.path(), "agent", &[]);
        attend_name(&mut turns, "agent", "session-one", &g);
        let held = stop(tool, "session-one", None);
        let frame = turns.answer(&author, 1, &held, true, &g).unwrap();
        assert_eq!(frame.verdict, WireVerdict::Park, "{case}");
        let due = turns.next_deadline().expect("armed");
        let at_due = gathered(repo.path(), "agent", &[]).at(due);
        let again = match case {
            "compaction" => {
                let Report::TurnEnd { stop: first, .. } = stop(tool, "session-one", None) else {
                    panic!("a stop")
                };
                turns.answer(
                    &author,
                    2,
                    &Report::Compacted {
                        stop: first,
                        deadline: u64::MAX,
                    },
                    true,
                    &at_due,
                )
            }
            _ => turns.answer(&author, 1, &held, false, &at_due),
        }
        .unwrap();
        let shown = turns.projection(&author, &at_due).attended;
        match case {
            "compaction" => {
                assert_eq!(again.verdict, WireVerdict::Park, "{case}");
                assert_eq!(shown[0].check_in.as_deref(), Some("check-in due"), "{case}");
            }
            _ => assert!(
                again.rendered.unwrap_or_default().starts_with("Check-in: "),
                "{case}"
            ),
        }
    }
}

/// A compaction is never taken for the Stop it follows, however its hook's
/// clock reads: one whose clock matches the Stop's carries nothing when
/// its placement names a later turn or is missing, and the check-in stays
/// owed. The Stop's held report, from a hook too old to say when it
/// started, is still handed it when re-served.
#[test]
fn a_compaction_with_the_stops_clock_is_not_its_report() {
    let session = "session-one";
    let report = |turn: Option<&str>, position: Option<u64>, started: Option<u64>| TurnEndReport {
        tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
        hook_started: started,
        tool: Tool::Claude,
        session: sid(session),
        place: TurnPlace {
            turn: turn.map(str::to_string),
            position,
            human_turn: false,
            read_to: None,
        },
        capped: false,
    };
    for (case, compacted) in [
        ("a later turn", report(Some("t2"), Some(200), Some(7))),
        ("no placement", report(None, None, Some(7))),
    ] {
        let repo = repo_with("claude", Tool::Claude, session);
        let author = label("claude");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let g = gathered(repo.path(), "claude", &[]);
        attend_name(&mut turns, "claude", session, &g);
        let stopped = Report::TurnEnd {
            stop: report(Some("t1"), Some(40), Some(7)),
            deadline: u64::MAX,
            questions: Vec::new(),
        };
        let parked = turns.answer(&author, 1, &stopped, true, &g).unwrap();
        assert_eq!(parked.verdict, WireVerdict::Park, "{case}");
        turns.lost(&author, 1, &g);
        let due = turns.next_deadline().expect("armed");
        let at_due = gathered(repo.path(), "claude", &[]).at(due);
        let compaction = Report::Compacted {
            stop: compacted,
            deadline: u64::MAX,
        };
        let frame = turns
            .answer(&author, 2, &compaction, true, &at_due)
            .unwrap();
        assert_eq!(frame.verdict, WireVerdict::Park, "{case}: {frame:?}");
        let shown = turns.projection(&author, &at_due).attended;
        assert_eq!(shown[0].check_in.as_deref(), Some("check-in due"), "{case}");
    }

    let repo = repo_with("claude", Tool::Claude, session);
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    attend_name(&mut turns, "claude", session, &g);
    let held = Report::TurnEnd {
        stop: report(None, None, None),
        deadline: u64::MAX,
        questions: Vec::new(),
    };
    assert_eq!(
        turns.answer(&author, 1, &held, true, &g).unwrap().verdict,
        WireVerdict::Park
    );
    let due = turns.next_deadline().expect("armed");
    let at_due = gathered(repo.path(), "claude", &[]).at(due);
    let again = turns.answer(&author, 1, &held, false, &at_due).unwrap();
    assert!(
        again.rendered.unwrap_or_default().starts_with("Check-in: "),
        "the held Stop of a hook too old to say when it started"
    );
}

/// The deadline verdict each tool takes: a heartbeat for Claude and
/// Codex, a renewal for OpenCode's plugin, a stated failure for Grok.
#[test]
fn a_parked_report_at_its_deadline_re_arms_without_spinning_opencode() {
    for tool in [Tool::Claude, Tool::Codex] {
        let frame = Turns::deadline_frame(tool);
        assert_eq!(frame.verdict, WireVerdict::Notify, "{tool:?}");
        assert_eq!(
            frame.rendered.as_deref(),
            Some(super::super::wake_render::REARM_REASON)
        );
    }
    assert_eq!(
        Turns::deadline_frame(Tool::OpenCode).verdict,
        WireVerdict::RenewWait
    );
    assert!(matches!(
        Turns::deadline_frame(Tool::Grok).verdict,
        WireVerdict::Diagnostic { .. }
    ));
}

/// What the Stop proves about the agent's questions is applied by the
/// monitor: the question its turn asked is over.
#[test]
fn a_stops_question_evidence_ends_the_question() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let dir = crate::agent_store::agents_root(repo.path()).join("claude");
    let key = super::super::question_state::Key {
        session: "session-one".into(),
        prompt: "p1".into(),
        tool_use: "t1".into(),
    };
    super::super::question_state::observe(
        &dir,
        [super::super::question_state::Observation::Asked {
            key,
            header: "Which?".into(),
            input: "h".into(),
        }],
    );
    assert!(super::super::question_state::asking(&dir, "session-one").is_some());
    let mut turns = Turns::new(repo.path().to_path_buf());
    let Report::TurnEnd { stop, deadline, .. } = stop(Tool::Claude, "session-one", None) else {
        unreachable!()
    };
    turns.observe_questions(
        &author,
        &Report::TurnEnd {
            stop,
            deadline,
            questions: vec![super::super::question_state::Observation::TurnOver {
                session: "session-one".into(),
                prompt: "p1".into(),
            }],
        },
    );
    assert!(super::super::question_state::asking(&dir, "session-one").is_none());
}

/// The receipt fixture's agent, on the roster so its role resolves.
fn receipt_fixture(tool: Tool) -> super::super::wake_receipt::fixtures::Fixture {
    let fixture = super::super::wake_receipt::fixtures::Fixture::new();
    roster(
        &fixture.repo,
        fixture.author.as_str(),
        tool,
        &fixture.session,
    );
    fixture
}

fn present_receipt(
    fixture: &super::super::wake_receipt::fixtures::Fixture,
    turns: &mut Turns,
    tool: Tool,
    conn: u64,
) -> (Frame, Gathered) {
    let g = Gathered::of(
        &fixture.repo,
        &fixture.author,
        Some((std::slice::from_ref(&fixture.item), Some(&fixture.cwd))),
    );
    let report = stop(tool, &fixture.session, None);
    let frame = turns
        .answer(&fixture.author, conn, &report, true, &g)
        .unwrap();
    (frame, g)
}

/// A presentation's receipt commits on its `Delivered`, after the hook's
/// flush, on every adapter, and leaves the work owed; a failed emit or a
/// closed carrier commits nothing.
#[tokio::test]
async fn a_receipt_follows_a_delivered_presentation_and_nothing_else() {
    for tool in [Tool::Codex, Tool::Claude, Tool::OpenCode] {
        let fixture = receipt_fixture(tool);
        let mut turns = Turns::new(fixture.repo.clone());
        let (frame, g) = present_receipt(&fixture, &mut turns, tool, 1);
        assert!(
            frame
                .rendered
                .as_deref()
                .is_some_and(|t| t.contains("do this")),
            "{frame:?}"
        );
        assert!(
            fixture.rows()[0].woken_at.is_none(),
            "choosing it is not delivering it"
        );
        std::fs::write(fixture.marker(), "flushed").unwrap();
        let commit = turns
            .result(
                &fixture.author,
                1,
                TurnResult::Delivered {
                    presentation: frame.presentation().unwrap().clone(),
                },
                &g,
            )
            .unwrap()
            .expect("a delivery commits");
        commit.run(&fixture.repo).await;
        assert!(
            fixture.output.exists(),
            "{tool:?}: the callback ran after the flush"
        );
        assert!(fixture.rows()[0].woken_at.is_some());
        assert!(!fixture.rows()[0].acked);
        assert!(fixture.rows()[0].reply.is_none());
    }
    for close in [false, true] {
        let fixture = receipt_fixture(Tool::Codex);
        let mut turns = Turns::new(fixture.repo.clone());
        let (frame, g) = present_receipt(&fixture, &mut turns, Tool::Codex, 1);
        if close {
            turns.closed(&fixture.author, 1, &g);
        } else {
            let failed = turns
                .result(
                    &fixture.author,
                    1,
                    TurnResult::EmitFailed {
                        presentation: frame.presentation().unwrap().clone(),
                        why: "broken pipe".into(),
                    },
                    &g,
                )
                .unwrap();
            assert!(failed.is_none());
        }
        assert!(!fixture.output.exists());
        assert!(fixture.rows()[0].woken_at.is_none());
    }
}

/// A binding replaced between the flush and the commit earns neither
/// delivery evidence nor a callback.
#[tokio::test]
async fn a_binding_replaced_before_the_commit_earns_nothing() {
    let fixture = receipt_fixture(Tool::Codex);
    let mut turns = Turns::new(fixture.repo.clone());
    let (frame, g) = present_receipt(&fixture, &mut turns, Tool::Codex, 1);
    let commit = turns
        .result(
            &fixture.author,
            1,
            TurnResult::Delivered {
                presentation: frame.presentation().unwrap().clone(),
            },
            &g,
        )
        .unwrap()
        .unwrap();
    crate::agent_store::bind_session_to_agent(
        &fixture.repo,
        &fixture.author,
        Tool::Codex,
        &sid("replacement-at-flush"),
    )
    .unwrap();
    std::fs::write(fixture.marker(), "flushed").unwrap();
    commit.run(&fixture.repo).await;
    assert!(fixture.rows()[0].woken_at.is_none());
    assert!(!fixture.output.exists());
}

/// Delivery evidence does not depend on a receipt command being set up.
#[tokio::test]
async fn presentation_is_independent_of_receipt_configuration() {
    let mut fixture = receipt_fixture(Tool::Codex);
    fixture.update_source(|source| source.receipt_command = None);
    let mut turns = Turns::new(fixture.repo.clone());
    let (frame, g) = present_receipt(&fixture, &mut turns, Tool::Codex, 1);
    turns
        .result(
            &fixture.author,
            1,
            TurnResult::Delivered {
                presentation: frame.presentation().unwrap().clone(),
            },
            &g,
        )
        .unwrap()
        .unwrap()
        .run(&fixture.repo)
        .await;
    assert!(fixture.rows()[0].woken_at.is_some());
    assert!(!fixture.output.exists());
}

/// A session start presents its owed work once, uncounted; its receipt
/// follows only where the context reaches the model, which is Claude's.
#[tokio::test]
async fn a_session_starts_receipt_follows_only_claudes_context() {
    for (tool, receipted) in [(Tool::Claude, true), (Tool::Codex, false)] {
        let fixture = receipt_fixture(tool);
        let mut turns = Turns::new(fixture.repo.clone());
        let g = Gathered::of(
            &fixture.repo,
            &fixture.author,
            Some((std::slice::from_ref(&fixture.item), Some(&fixture.cwd))),
        );
        let report = Report::SessionStart {
            tool,
            session: sid(&fixture.session),
            deadline: u64::MAX,
        };
        let frame = turns.answer(&fixture.author, 1, &report, true, &g).unwrap();
        std::fs::write(fixture.marker(), "flushed").unwrap();
        if let Some(commit) = turns
            .result(
                &fixture.author,
                1,
                TurnResult::Delivered {
                    presentation: frame.presentation().expect("presented").clone(),
                },
                &g,
            )
            .unwrap()
        {
            commit.run(&fixture.repo).await;
        }
        assert_eq!(fixture.output.exists(), receipted, "{tool:?}");
        assert_eq!(fixture.rows()[0].woken_at.is_some(), receipted, "{tool:?}");
        assert_eq!(
            turns.state(&fixture.author).and_then(|s| s.repeat.as_ref()),
            None,
            "a session start is not a repeat"
        );
    }
}

/// A receipt callback that fails leaves the delivery evidence in place and
/// replaces only Claude's bounded diagnostic file.
#[tokio::test]
async fn a_failing_receipt_callback_keeps_the_evidence_and_bounds_its_diagnostic() {
    let mut fixture = receipt_fixture(Tool::Claude);
    fixture.update_source(|source| {
        source.receipt_command = Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            // One write, not a shell loop: the phase allows a callback 800ms,
            // and a loaded runner spent that looping, so it timed out instead.
            "cat >/dev/null; printf '%0128000d' 0 >&2; exit 7".into(),
        ])
    });
    let mut turns = Turns::new(fixture.repo.clone());
    let (frame, g) = present_receipt(&fixture, &mut turns, Tool::Claude, 1);
    turns
        .result(
            &fixture.author,
            1,
            TurnResult::Delivered {
                presentation: frame.presentation().unwrap().clone(),
            },
            &g,
        )
        .unwrap()
        .unwrap()
        .run(&fixture.repo)
        .await;
    let diagnostic = std::fs::read(super::super::wake_receipt::diagnostic_path(
        &fixture.repo,
        &fixture.author,
    ))
    .unwrap();
    assert!(diagnostic.len() <= super::super::wake_receipt::DIAGNOSTIC_BYTES);
    assert!(String::from_utf8(diagnostic).unwrap().contains("exited"));
    assert!(
        fixture.rows()[0].woken_at.is_some(),
        "a callback failure cannot erase wake evidence"
    );
    assert!(!fixture.rows()[0].acked);
    assert!(fixture.rows()[0].reply.is_none());
}

/// The role a presentation is worded for is the roster's when it is made,
/// not when the hook first reported: a parked report re-stepped after a
/// roster change names the new role.
#[test]
fn a_presentation_is_worded_for_the_role_the_roster_gives_now() {
    let repo = repo_with("codex", Tool::Codex, "sess-role");
    let author = label("codex");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let report = stop(Tool::Codex, "sess-role", None);
    let parked = turns
        .answer(
            &author,
            1,
            &report,
            true,
            &gathered(repo.path(), "codex", &[]),
        )
        .unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park);
    crate::cli::agent::add_repo_roster_agent(
        repo.path(),
        &label("other"),
        crate::cli::teams_config::AgentDescription {
            tool: Tool::Claude,
            launch: None,
            initial_prompt: None,
        },
        crate::cli::teams_config::RosterRole::Commit,
    )
    .unwrap();
    crate::cli::agent::set_repo_master(repo.path(), &label("other")).unwrap();
    let frame = turns
        .answer(
            &author,
            1,
            &report,
            false,
            &gathered(repo.path(), "codex", &[message("1")]),
        )
        .unwrap();
    let text = frame.rendered.expect("presented");
    assert!(
        text.starts_with("Clank: work for `codex` (reviewer)"),
        "{text}"
    );
}

/// Grok's native Stop is answered by the native rule, before any fold:
/// it needs no owed work, presents nothing, and holds no presentation.
#[test]
fn a_grok_handoff_is_answered_without_waiting_for_a_fold() {
    let repo = repo_with("grok", Tool::Grok, "session-one");
    let author = label("grok");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let unfolded = Gathered::of(repo.path(), &author, None);
    let handoff = Report::Handoff {
        tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
        hook_started: later(),
        session: sid("session-one"),
        continued: false,
        deadline: u64::MAX,
        tool: Tool::Grok,
        place: None,
        capped: false,
    };
    let frame = turns
        .answer(&author, 1, &handoff, true, &unfolded)
        .expect("answered unfolded");
    assert_eq!(frame.verdict, WireVerdict::Notify);
    assert_eq!(
        frame.rendered.as_deref(),
        Some(clank_core::harness::grok::ARM_WAIT)
    );
    let frame = turns
        .answer(
            &author,
            2,
            &handoff,
            true,
            &Gathered::of(repo.path(), &author, None).waiting(true),
        )
        .unwrap();
    assert_eq!(frame.verdict, silent(SilentReason::WaitArmed));
    assert!(turns.state(&author).is_none_or(|s| s.outstanding.is_none()));

    attend_name(&mut turns, "grok", "session-one", &unfolded);
    for conn in 3..6 {
        turns
            .answer(&author, conn, &handoff, true, &unfolded)
            .unwrap();
    }
    assert_eq!(
        turns.projection(&author, &unfolded).attended.len(),
        1,
        "Stops without a listing end no declaration"
    );
    let listed = |tasks: serde_json::Value| Report::Handoff {
        tasks: clank_core::turn_policy::TaskSnapshot::Known(serde_json::from_value(tasks).unwrap()),
        hook_started: later(),
        session: sid("session-one"),
        continued: false,
        deadline: u64::MAX,
        tool: Tool::Grok,
        place: None,
        capped: false,
    };
    let running = listed(serde_json::json!([{"id": "g1", "type": "subagent",
        "status": "running", "description": SUBAGENT, "agentType": "explore"}]));
    let frame = turns.answer(&author, 6, &running, true, &unfolded).unwrap();
    assert_eq!(
        frame.rendered.as_deref(),
        Some(clank_core::harness::grok::ARM_WAIT)
    );
    assert_eq!(
        turns.state(&author).unwrap().attendances[0].task(),
        Some("g1"),
        "resolved by Grok's own listing, and persisted"
    );
    turns
        .answer(&author, 7, &running, false, &unfolded)
        .unwrap();
    turns
        .answer(&author, 8, &listed(serde_json::json!([])), false, &unfolded)
        .unwrap();
    assert_eq!(
        turns.projection(&author, &unfolded).attended.len(),
        1,
        "a re-step is no Stop"
    );
    turns
        .answer(&author, 9, &listed(serde_json::json!([])), true, &unfolded)
        .unwrap();
    assert!(
        turns.projection(&author, &unfolded).attended.is_empty(),
        "Grok stopped listing it: the declaration is over"
    );
}

fn ask_and_answer(repo: &Path, who: &str, name: &str, question: &str, answer: &str) {
    crate::cli::block::ask(repo, &label(who), name, question).unwrap();
    crate::cli::block::answer_block(repo, name, answer, None).unwrap();
}

/// What the monitor would owe `who` from its blocks right now.
fn owed_blocks(repo: &Path, who: &str) -> Vec<clank_core::wait::WaitItem> {
    crate::cli::wait::block_items(repo, &label(who))
}

/// Whether any file of block `name` is left.
fn block_left(repo: &Path, name: &str) -> bool {
    [
        format!(".clank/blocks/{name}.md"),
        format!(".clank/unblocks/{name}.md"),
        format!(".clank/blocks/{name}.creator"),
    ]
    .iter()
    .any(|p| repo.join(p).exists())
}

fn idle_stop() -> Report {
    stop(Tool::Claude, "session-one", None)
}

/// Present what is owed now on connection `conn`, and return the frame
/// with the commit its `Delivered` makes.
fn present_owed(turns: &mut Turns, repo: &Path, conn: u64) -> (Frame, Option<Commit>) {
    let author = label("claude");
    let g = gathered(repo, "claude", &owed_blocks(repo, "claude"));
    let frame = turns.answer(&author, conn, &idle_stop(), true, &g).unwrap();
    let presentation = frame.presentation().expect("presented").clone();
    let commit = turns
        .result(&author, conn, TurnResult::Delivered { presentation }, &g)
        .unwrap();
    (frame, commit)
}

/// An answer delivered in one emitted wake deletes its block: nothing of
/// it is left, and the next turn end, even from a restarted monitor,
/// carries no `unblocked` item.
#[tokio::test]
async fn a_delivered_answer_leaves_no_block_files() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    ask_and_answer(repo.path(), "claude", "q", "Proceed?", "yes");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let (frame, commit) = present_owed(&mut turns, repo.path(), 1);
    let text = frame.rendered.expect("rendered");
    assert!(text.contains("unblocked: q: yes"), "{text}");
    assert!(!text.contains("block clean"), "{text}");
    commit.expect("a delivery commits").run(repo.path()).await;
    assert!(!block_left(repo.path(), "q"));
    assert!(owed_blocks(repo.path(), "claude").is_empty());

    let mut restarted = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &owed_blocks(repo.path(), "claude"));
    let frame = restarted
        .answer(&label("claude"), 2, &idle_stop(), true, &g)
        .unwrap();
    assert!(
        frame
            .rendered
            .as_deref()
            .is_none_or(|t| !t.contains("unblocked")),
        "a restarted monitor does not present a delivered answer: {frame:?}"
    );
}

/// An emit that failed deletes nothing: the answer stays, and the next
/// wake delivers it.
#[tokio::test]
async fn an_answer_whose_emit_failed_is_delivered_by_the_next_wake() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    ask_and_answer(repo.path(), "claude", "q", "Proceed?", "yes");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &owed_blocks(repo.path(), "claude"));
    let failed = turns.answer(&author, 1, &idle_stop(), true, &g).unwrap();
    let presentation = failed.presentation().unwrap().clone();
    let emit_failed = TurnResult::EmitFailed {
        presentation,
        why: "broken pipe".into(),
    };
    assert!(turns.result(&author, 1, emit_failed, &g).unwrap().is_none());
    let unanswered = turns.answer(&author, 2, &idle_stop(), true, &g).unwrap();
    assert!(unanswered.presentation().is_some());
    turns.closed(&author, 2, &g);
    assert!(block_left(repo.path(), "q"));
    let again = owed_blocks(repo.path(), "claude");
    assert!(
        matches!(
            again.as_slice(),
            [clank_core::wait::WaitItem::Unblocked { .. }]
        ),
        "{again:?}"
    );
    let (frame, commit) = present_owed(&mut turns, repo.path(), 3);
    assert!(frame.rendered.unwrap().contains("unblocked: q: yes"));
    commit.expect("delivered").run(repo.path()).await;
    assert!(!block_left(repo.path(), "q"));
}

/// The binding moves on, between the delivery and its commit or after
/// both: the session that saw the answer was its delivery, so the
/// successor is shown nothing again.
#[tokio::test]
async fn after_a_master_rebind_nothing_is_replayed() {
    for rebind_before_commit in [true, false] {
        let repo = repo_with("claude", Tool::Claude, "session-one");
        ask_and_answer(repo.path(), "claude", "q", "Proceed?", "yes");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let (_, commit) = present_owed(&mut turns, repo.path(), 1);
        let rebind = || {
            crate::agent_store::bind_session_to_agent(
                repo.path(),
                &label("claude"),
                Tool::Claude,
                &sid("session-two"),
            )
            .unwrap()
        };
        if rebind_before_commit {
            rebind();
        }
        commit.unwrap().run(repo.path()).await;
        if !rebind_before_commit {
            rebind();
        }
        let case = format!("rebind before commit: {rebind_before_commit}");
        assert!(!block_left(repo.path(), "q"), "{case}");
        assert!(owed_blocks(repo.path(), "claude").is_empty(), "{case}");
    }
}

/// Two answered blocks, one presented: only that one is deleted.
#[tokio::test]
async fn only_the_presented_answer_is_deleted() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    ask_and_answer(repo.path(), "claude", "first", "One?", "yes");
    ask_and_answer(repo.path(), "claude", "second", "Two?", "no");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let (frame, commit) = present_owed(&mut turns, repo.path(), 1);
    let text = frame.rendered.unwrap();
    assert!(
        text.contains("unblocked: first: yes") && !text.contains("second"),
        "{text}"
    );
    commit.unwrap().run(repo.path()).await;
    assert!(!block_left(repo.path(), "first"));
    assert!(block_left(repo.path(), "second"));
    let (frame, _) = present_owed(&mut turns, repo.path(), 2);
    assert!(frame.rendered.unwrap().contains("unblocked: second: no"));
}

/// Present answer A, deliver it another way, then ask the same question
/// again and give it the same answer. A's delayed commit deletes nothing,
/// whether it lands at once or after the monitor restarted: the new
/// occurrence is a different item and stays owed.
#[tokio::test]
async fn a_delayed_completion_after_identical_reuse_deletes_nothing() {
    for interleave in ["direct", "restart"] {
        let repo = repo_with("claude", Tool::Claude, "session-one");
        ask_and_answer(repo.path(), "claude", "q", "Proceed?", "yes");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let first_owed = owed_blocks(repo.path(), "claude");
        let (_, commit) = present_owed(&mut turns, repo.path(), 1);
        let late = commit.expect("delivered");
        crate::cli::block::test_complete(repo.path(), "q");

        ask_and_answer(repo.path(), "claude", "q", "Proceed?", "yes");
        if interleave == "restart" {
            turns = Turns::new(repo.path().to_path_buf());
        }
        let second_owed = owed_blocks(repo.path(), "claude");
        let identity = |items: &[clank_core::wait::WaitItem]| {
            super::super::wake_render::mirror(items, None)[0].identity()
        };
        assert_ne!(
            identity(&first_owed),
            identity(&second_owed),
            "{interleave}: identical text, a different occurrence"
        );

        late.run(repo.path()).await;
        assert!(block_left(repo.path(), "q"), "{interleave}");
        assert_eq!(
            owed_blocks(repo.path(), "claude"),
            second_owed,
            "{interleave}: the new occurrence stays owed"
        );
        let (frame, _) = present_owed(&mut turns, repo.path(), 2);
        assert!(
            frame.rendered.unwrap().contains("unblocked: q: yes"),
            "{interleave}"
        );
    }
}

/// While attending, a delivery renders only the work this session has not
/// received, and what it received survives a monitor restart in its turn
/// record.
#[test]
fn an_attending_delivery_renders_only_unreceived_work_across_a_restart() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let report = stop(Tool::Claude, "session-one", None);
    let mut turns = Turns::new(repo.path().to_path_buf());
    let one = gathered(repo.path(), "claude", &[message("1")]);
    let frame = turns.answer(&author, 1, &report, true, &one).unwrap();
    let presentation = frame.presentation().expect("never received").clone();
    turns
        .result(&author, 1, TurnResult::Delivered { presentation }, &one)
        .unwrap();
    turns
        .attend(
            &author,
            run_request("session-one", "test run", this_process()),
            &one,
        )
        .unwrap();

    let mut back = Turns::new(repo.path().to_path_buf());
    let frame = back.answer(&author, 2, &report, true, &one).unwrap();
    assert_eq!(frame.verdict, WireVerdict::Park);
    let both = gathered(repo.path(), "claude", &[message("1"), message("2")]);
    let frame = back.answer(&author, 3, &report, true, &both).unwrap();
    let text = frame.rendered.unwrap_or_default();
    assert!(
        text.contains("messages@2") && !text.contains("messages@1"),
        "{text}"
    );
}

/// The monitor's set of agents a user command waits on reaches the model:
/// a parked Claude report stepped again ends silently with the reason, and
/// clearing the set parks it again.
#[test]
fn a_parked_report_ends_while_a_user_command_waits_for_its_agent() {
    let repo = repo_with("claude", Tool::Claude, "session-uc");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    let report = stop(Tool::Claude, "session-uc", None);
    let first = turns.answer(&author, 1, &report, true, &g).unwrap();
    assert_eq!(first.verdict, WireVerdict::Park);
    turns.set_user_commands([author.clone()].into_iter().collect());
    let released = turns.answer(&author, 1, &report, false, &g).unwrap();
    assert_eq!(released.verdict, silent(SilentReason::UserCommand));
    turns.set_user_commands(Default::default());
    let parked = turns.answer(&author, 1, &report, false, &g).unwrap();
    assert_eq!(parked.verdict, WireVerdict::Park);
}

/// Only the kernel's word that the process ended, or another birth under
/// its pid, is gone; a denied, failed or unrecognisable read is unknown.
#[test]
fn only_an_explicit_end_or_another_birth_is_a_gone_process() {
    use crate::proc_identity::ProcToken;
    use crate::proc_identity::inspect::{Inspection, ProcessDetails, ProcessState, Unavailable};
    let token = ProcToken::MacStart { sec: 5, usec: 6 };
    let proof = shell_proof(4242, &token);
    let details = |state| {
        Inspection::Verified(ProcessDetails {
            pid: 4242,
            birth: token.clone(),
            observed_at: time::OffsetDateTime::UNIX_EPOCH,
            argv: Ok(Vec::new()),
            state,
            parent: Ok(1),
            group: Ok(1),
        })
    };
    let cases = [
        (details(Ok(ProcessState::Sleeping)), Presence::Live),
        (
            details(Err(Unavailable::Io(std::io::ErrorKind::PermissionDenied))),
            Presence::Live,
        ),
        (details(Ok(ProcessState::Zombie)), Presence::Gone),
        (Inspection::Ended, Presence::Gone),
        (Inspection::Mismatched, Presence::Gone),
        (
            Inspection::Unavailable(Unavailable::Io(std::io::ErrorKind::PermissionDenied)),
            Presence::Unknown,
        ),
        (
            Inspection::Unavailable(Unavailable::Io(std::io::ErrorKind::Interrupted)),
            Presence::Unknown,
        ),
        (
            Inspection::Unavailable(Unavailable::Unsupported),
            Presence::Unknown,
        ),
        (
            Inspection::Unavailable(Unavailable::Malformed),
            Presence::Unknown,
        ),
    ];
    for (seen, want) in cases {
        let label = format!("{seen:?}");
        assert_eq!(presence_of(&proof, |_, _| seen), want, "{label}");
    }
    for token in ["not json", r#"{"v":"future9","x":1}"#] {
        let unreadable = clank_core::turn_policy::ShellProof {
            pid: 4242,
            token: token.into(),
        };
        let seen = presence_of(&unreadable, |pid, t| {
            if matches!(t, ProcToken::Unrecognised) {
                Inspection::Unavailable(Unavailable::Unsupported)
            } else {
                panic!("{pid}: a malformed token is never inspected")
            }
        });
        assert_eq!(seen, Presence::Unknown, "{token}");
    }
}

/// A registered run whose identity cannot be read is kept; the same run
/// under a confirmed other birth ends.
#[test]
fn an_unreadable_run_is_kept_and_does_not_end() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    let unreadable = clank_core::turn_policy::ShellProof {
        pid: std::process::id() as i32,
        token: r#"{"v":"future9"}"#.into(),
    };
    turns
        .attend(
            &author,
            run_request("session-one", "odd run", unreadable),
            &g,
        )
        .unwrap();
    turns
        .attend(
            &author,
            run_request("session-one", "test run", reborn()),
            &g,
        )
        .unwrap();
    assert!(turns.end_gone_runs(&author, &g));
    assert!(!turns.end_gone_runs(&author, &g));
    let shown = turns.projection(&author, &g).attended;
    assert_eq!(
        shown.iter().map(|a| a.task.as_str()).collect::<Vec<_>>(),
        ["odd run"]
    );
    assert_eq!(
        shown[0].unqualified.as_deref(),
        Some("process cannot be seen")
    );
}

/// A registration that cannot be written is refused and leaves nothing
/// behind: the monitor never acknowledges a run a restart would lose, so
/// `clank run` never execs it.
#[test]
fn a_registration_that_cannot_be_written_is_refused() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    let dir = crate::agent_store::agents_root(repo.path()).join("claude");
    let unwritable = crate::agent_store::state::tests::unwritable(&dir);
    let refused = turns
        .attend(
            &author,
            run_request("session-one", "test run", this_process()),
            &g,
        )
        .expect_err("not durable, not accepted");
    assert!(refused.contains("nothing was recorded"), "{refused}");
    assert!(turns.projection(&author, &g).attended.is_empty());
    assert_eq!(turns.next_deadline(), None);
    assert!(!turns.end_gone_runs(&author, &g));

    drop(unwritable);
    turns
        .attend(
            &author,
            run_request("session-one", "test run", this_process()),
            &g,
        )
        .expect("once it can be written, it is accepted");
    assert!(super::stored_record(&dir).is_some());
}

fn presented(turns: &mut Turns, conn: u64, g: &Gathered) -> PresentationId {
    let frame = turns
        .answer(
            &label("agent"),
            conn,
            &stop(Tool::Codex, "session-one", Some(conn)),
            true,
            g,
        )
        .unwrap();
    frame
        .presentation()
        .unwrap_or_else(|| panic!("owed work is presented: {frame:?}"))
        .clone()
}

fn evidence(turns: &Turns, repo: &Path, session: &str) -> crate::cli::ledger::Evidence {
    crate::cli::ledger::Evidence {
        delivered: crate::cli::presentation::delivered_to(
            &crate::agent_store::agents_root(repo).join("agent"),
            session,
        ),
        in_flight: turns.in_flight(&label("agent")),
    }
}

/// A live carrier whose presentation never settles is a delivery in
/// progress only until [`clank_core::turn_policy::DELIVERY_RESULT_WITHIN`]
/// has passed. Then custody fails it: nothing is in flight, the item is
/// not delivered, the carrier's late success is refused and commits
/// nothing, and the next Stop is presented the work afresh rather than
/// parked behind a presentation that will never end.
#[tokio::test]
async fn a_carrier_that_never_answers_is_given_up_at_the_result_bound() {
    use crate::cli::ledger::{Delivery, delivery};
    use clank_core::turn_policy::DELIVERY_RESULT_WITHIN;
    const T0: Ms = 1_000_000;
    let repo = repo_with("agent", Tool::Codex, "session-one");
    let author = label("agent");
    let owed = [message("m1")];
    let identity = crate::cli::wake_render::mirror(&owed, None)[0].identity();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let at = |now| gathered(repo.path(), "agent", &owed).at(now);

    let stuck = presented(&mut turns, 1, &at(T0));
    let expires = T0 + DELIVERY_RESULT_WITHIN;
    assert_eq!(
        turns.next_deadline(),
        Some(expires),
        "the bound wakes the loop"
    );
    assert_eq!(
        turns.in_flight(&author),
        Some((vec![identity.clone()], expires / 1000))
    );
    let seen = |turns: &Turns, now: Ms| {
        delivery(
            &identity,
            &evidence(turns, repo.path(), "session-one"),
            now / 1000,
        )
    };
    assert_eq!(seen(&turns, T0), Delivery::InFlight(expires / 1000));
    let parked = turns
        .answer(
            &author,
            2,
            &stop(Tool::Codex, "session-one", Some(2)),
            true,
            &at(T0 + 5),
        )
        .unwrap();
    assert_eq!(
        parked.verdict,
        WireVerdict::Park,
        "nothing new while it flies"
    );

    assert!(turns.overdue_authors(expires - 1).is_empty());
    assert!(!turns.expire(&author, &at(expires - 1)), "inside its bound");
    assert!(turns.presenting(&author));

    assert_eq!(
        turns.overdue_authors(expires),
        std::slice::from_ref(&author)
    );
    assert!(turns.expire(&author, &at(expires)));
    assert!(!turns.presenting(&author));
    assert_eq!(
        turns.next_deadline(),
        None,
        "and the bound is not due again"
    );
    assert_eq!(turns.in_flight(&author), None);
    assert_eq!(seen(&turns, expires), Delivery::NotDelivered);
    assert_eq!(
        turns.carrier(1),
        None,
        "its carrier answers for nothing now"
    );

    let late = turns.result(
        &author,
        1,
        TurnResult::Delivered {
            presentation: stuck.clone(),
        },
        &at(expires + 5),
    );
    assert!(
        late.is_err(),
        "a late success is refused: {:?}",
        late.ok().map(|c| c.is_some())
    );
    assert_eq!(seen(&turns, expires + 5), Delivery::NotDelivered);

    let again = presented(&mut turns, 3, &at(expires + 10));
    assert_ne!(again, stuck, "the work is presented afresh, on a new bound");
    assert_eq!(
        turns.next_deadline(),
        Some(expires + 10 + DELIVERY_RESULT_WITHIN)
    );
}

/// Only a positive result proves a delivery. A failed emit and a closed
/// connection leave the item undelivered; a `Delivered` writes the bound
/// session's receipt before any backend callback runs, so a callback that
/// is still pending, or never comes, undoes nothing.
#[tokio::test]
async fn only_a_positive_result_establishes_a_delivery() {
    use crate::cli::ledger::{Delivery, delivery};
    let repo = repo_with("agent", Tool::Codex, "session-one");
    let author = label("agent");
    let owed = [message("m1")];
    let identity = crate::cli::wake_render::mirror(&owed, None)[0].identity();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "agent", &owed);
    let seen = |turns: &Turns| {
        delivery(
            &identity,
            &evidence(turns, repo.path(), "session-one"),
            crate::cli::recovery::unix_now(),
        )
    };

    let failed = presented(&mut turns, 1, &g);
    let commit = turns
        .result(
            &author,
            1,
            TurnResult::EmitFailed {
                presentation: failed,
                why: "nothing reached the agent".into(),
            },
            &g,
        )
        .unwrap();
    assert!(commit.is_none(), "a failed emit commits nothing");
    assert_eq!(seen(&turns), Delivery::NotDelivered);

    presented(&mut turns, 2, &g);
    turns.closed(&author, 2, &g);
    assert_eq!(
        seen(&turns),
        Delivery::NotDelivered,
        "a result that never came"
    );

    let delivered = presented(&mut turns, 3, &g);
    let commit = turns
        .result(
            &author,
            3,
            TurnResult::Delivered {
                presentation: delivered,
            },
            &g,
        )
        .unwrap()
        .expect("a delivery commits");
    assert_eq!(
        seen(&turns),
        Delivery::NotDelivered,
        "not before it is recorded"
    );
    // The record alone, as `Commit::run` makes it before it dispatches a
    // single receipt callback.
    crate::cli::presentation::record_delivered(
        repo.path(),
        &author,
        Tool::Codex,
        "session-one",
        &crate::cli::presentation::Carried {
            events: Vec::new(),
            answers: Vec::new(),
            identities: commit.presented().to_vec(),
        },
        || true,
        &crate::upgrade::process().settling(),
    );
    assert_eq!(
        seen(&turns),
        Delivery::Delivered,
        "with every callback still pending"
    );

    let other = crate::cli::ledger::Evidence {
        delivered: crate::cli::presentation::delivered_to(
            &crate::agent_store::agents_root(repo.path()).join("agent"),
            "session-two",
        ),
        in_flight: None,
    };
    assert_eq!(
        delivery(&identity, &other, 0),
        Delivery::NotDelivered,
        "and it proves nothing to any other session"
    );
}

/// A wake that reached the model through the monitor leaves the bound
/// session's receipt for every item it carried; one whose session lost
/// the label before it was recorded leaves none.
#[tokio::test]
async fn a_committed_delivery_leaves_the_bound_sessions_receipt() {
    let repo = repo_with("agent", Tool::Codex, "session-one");
    let author = label("agent");
    let owed = [message("m1")];
    let identity = crate::cli::wake_render::mirror(&owed, None)[0].identity();
    let dir = crate::agent_store::agents_root(repo.path()).join("agent");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "agent", &owed);
    let deliver = |turns: &mut Turns, conn| {
        let presentation = presented(turns, conn, &g);
        turns
            .result(&author, conn, TurnResult::Delivered { presentation }, &g)
            .unwrap()
            .expect("a delivery commits")
    };

    deliver(&mut turns, 1).run(repo.path()).await;
    assert!(
        crate::cli::presentation::delivered_to(&dir, "session-one").contains_key(&identity),
        "the session that saw it holds its receipt"
    );

    let commit = deliver(&mut turns, 2);
    crate::agent_store::bind_session_to_agent(
        repo.path(),
        &author,
        Tool::Codex,
        &sid("session-two"),
    )
    .unwrap();
    commit.run(repo.path()).await;
    assert_eq!(
        crate::agent_store::state::tests::raw(&dir).pointer("/bound/delivered"),
        None,
        "a session that no longer holds the label is given no receipt"
    );
}

fn turn_record(
    fixture: &super::super::wake_receipt::fixtures::Fixture,
) -> Option<serde_json::Value> {
    super::stored_record(
        &crate::agent_store::agents_root(&fixture.repo).join(fixture.author.as_str()),
    )
}

/// A newer clank installed after a presentation left and before its
/// result came back. The monitor is stale from that moment: it answers
/// no other report and writes nothing new. The presentation it had
/// already handed out is still settled in full, its result on disk and
/// its receipts committed, and only then is the monitor at the point
/// where going loses nothing.
#[tokio::test]
async fn an_install_between_a_presentation_and_its_result_loses_neither() {
    use crate::upgrade::Standing;
    let fixture = receipt_fixture(Tool::Claude);
    let installed = crate::upgrade::tests::Installed::current();
    let authority = installed.authority();
    // Every writer the commit reaches answers to the same authority, as
    // in the monitor, so one that asked for a new permit would show.
    let _as = crate::upgrade::tests::AsProcess::of(&authority);
    let mut turns = Turns::new(fixture.repo.clone()).guarded_by(authority.clone());
    let (frame, g) = present_receipt(&fixture, &mut turns, Tool::Claude, 1);
    let presentation = frame.presentation().expect("presented").clone();
    let in_flight = turn_record(&fixture);

    installed.replace(1);
    assert!(
        matches!(authority.look(), Standing::Quiescing { in_flight: 1, .. }),
        "{:?}",
        authority.standing()
    );
    assert_eq!(
        turns.answer(
            &fixture.author,
            2,
            &stop(Tool::Claude, &fixture.session, None),
            true,
            &g
        ),
        None,
        "a stale monitor answers nothing new"
    );
    assert_eq!(turn_record(&fixture), in_flight);

    std::fs::write(fixture.marker(), "flushed").unwrap();
    let commit = turns
        .result(
            &fixture.author,
            1,
            TurnResult::Delivered { presentation },
            &g,
        )
        .unwrap()
        .expect("the delivery commits");
    let stored = turn_record(&fixture).unwrap();
    assert!(
        stored["outstanding"].is_null(),
        "the result was not written: {stored}"
    );
    assert!(
        matches!(authority.standing(), Standing::Quiescing { .. }),
        "its receipts are still owed"
    );
    commit.run(&fixture.repo).await;
    assert!(
        fixture.rows()[0].woken_at.is_some(),
        "the receipt committed"
    );
    assert!(
        matches!(authority.standing(), Standing::Replaceable { .. }),
        "{:?}",
        authority.standing()
    );
}

/// The same install, and a hook that never answers: its carrier closing
/// fails the presentation, on disk too, and the monitor is free to go.
/// Freezing writes never leaves it waiting on something it may not write.
#[test]
fn a_stale_monitors_failed_presentation_is_written_and_frees_it() {
    use crate::upgrade::Standing;
    let fixture = receipt_fixture(Tool::Claude);
    let installed = crate::upgrade::tests::Installed::current();
    let authority = installed.authority();
    let mut turns = Turns::new(fixture.repo.clone()).guarded_by(authority.clone());
    let (_, g) = present_receipt(&fixture, &mut turns, Tool::Claude, 1);
    installed.replace(1);
    assert!(matches!(authority.look(), Standing::Quiescing { .. }));

    turns.closed(&fixture.author, 1, &g);
    let stored = turn_record(&fixture).unwrap();
    assert!(stored["outstanding"].is_null(), "{stored}");
    assert!(matches!(authority.standing(), Standing::Replaceable { .. }));
}

/// A monitor already stale when a Stop arrives steps nothing and writes
/// nothing: the report is whole for the monitor that follows.
#[test]
fn a_stale_monitor_answers_no_report_and_writes_no_turn_state() {
    let fixture = receipt_fixture(Tool::Claude);
    let installed = crate::upgrade::tests::Installed::current();
    let mut turns = Turns::new(fixture.repo.clone()).guarded_by(installed.authority());
    installed.replace(1);
    let g = Gathered::of(
        &fixture.repo,
        &fixture.author,
        Some((std::slice::from_ref(&fixture.item), Some(&fixture.cwd))),
    );
    for report in [
        stop(Tool::Claude, &fixture.session, None),
        Report::Handoff {
            session: sid(&fixture.session),
            continued: false,
            tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
            hook_started: later(),
            deadline: u64::MAX,
            tool: Tool::Grok,
            place: None,
            capped: false,
        },
    ] {
        assert_eq!(turns.answer(&fixture.author, 1, &report, true, &g), None);
    }
    assert!(!turns.presenting(&fixture.author));
    assert!(turn_record(&fixture).is_none());
}

const IMPLEMENT_X: &str = "Implement X";

fn listed_task(id: &str, kind: &str, description: &str) -> clank_core::BackgroundTask {
    clank_core::BackgroundTask::from(serde_json::json!({
        "id": id, "type": kind, "status": "running", "description": description,
    }))
}

/// The agent's Stop at hook time `at`, in turn `turn`, listing `tasks`.
fn listing_stop(
    session: &str,
    turn: &str,
    at: Ms,
    tasks: Vec<clank_core::BackgroundTask>,
) -> Report {
    Report::TurnEnd {
        stop: TurnEndReport {
            tool: Tool::Claude,
            session: sid(session),
            place: TurnPlace {
                turn: Some(turn.into()),
                position: Some(40),
                human_turn: false,
                read_to: None,
            },
            tasks: clank_core::turn_policy::TaskSnapshot::Known(tasks),
            hook_started: Some(at),
            capped: false,
        },
        deadline: u64::MAX,
        questions: Vec::new(),
    }
}

/// A subagent's stop at hook time `at`, its hook having read the agent's
/// record in turn `turn`.
fn child_stop(
    session: &str,
    child: &str,
    turn: &str,
    at: Option<Ms>,
    tasks: Vec<clank_core::BackgroundTask>,
) -> Report {
    Report::Child {
        tool: Tool::Claude,
        seen: clank_core::turn_policy::ChildReport {
            session: sid(session),
            child: child.into(),
            hook_started: at,
            seen: clank_core::turn_policy::ChildSeen::Stopped {
                tasks: clank_core::turn_policy::TaskSnapshot::Known(tasks),
                agent: TurnPlace {
                    turn: Some(turn.into()),
                    position: Some(40),
                    human_turn: false,
                    read_to: None,
                },
            },
        },
        deadline: u64::MAX,
    }
}

fn child_start(session: &str, child: &str, at: Option<Ms>) -> Report {
    Report::Child {
        tool: Tool::Claude,
        seen: clank_core::turn_policy::ChildReport {
            session: sid(session),
            child: child.into(),
            hook_started: at,
            seen: clank_core::turn_policy::ChildSeen::Started,
        },
        deadline: u64::MAX,
    }
}

fn recorded(turns: &mut Turns, author: &AgentLabel, report: &Report, g: &Gathered) {
    assert_eq!(
        turns.answer(author, 9, report, true, g),
        Some(Frame::bare(WireVerdict::Recorded)),
        "{report:?}"
    );
}

/// What status and the TUI say of a declared subagent that has stopped.
/// Parked on a task the agent could not have started, the row names the
/// task; where the agent's turn was open it adds that the task may be the
/// agent's own; after a start that could not be ordered it says the
/// subagent may be running again. A running one says none of it. Each is
/// taken with no fold, is written to its turn record, and reads the same to a
/// monitor started afterwards.
#[test]
fn a_parked_attendance_says_what_it_rests_on() {
    let now = time::OffsetDateTime::now_utc();
    let shell = || listed_task("s1", "shell", "Run the mutation checks");
    let subagent = || listed_task("x1", "subagent", IMPLEMENT_X);
    let rows = |turns: &mut Turns, author: &AgentLabel, g: &Gathered| {
        let attended = turns.projection(author, g).attended;
        let [row] = attended.as_slice() else {
            panic!("one attendance: {attended:?}");
        };
        let age = row.age(now).expect("it has an age");
        (
            row.rests_on.clone(),
            row.summary(now).replace(&age, "AGE"),
            row.line(now).replace(&age, "AGE"),
        )
    };
    for (childs_turn, rests_on) in [
        ("prompt-1", "waiting on shell \"Run the mutation checks\""),
        (
            "prompt-2",
            "waiting on shell \"Run the mutation checks\" (may be yours)",
        ),
    ] {
        let repo = repo_with("claude", Tool::Claude, "session-one");
        let author = label("claude");
        let mut turns = Turns::new(repo.path().to_path_buf());
        let g = gathered(repo.path(), "claude", &[]);
        let unfolded = Gathered::of(repo.path(), &author, None);
        turns
            .attend(
                &author,
                AttendRequest::Declare {
                    session: sid("session-one"),
                    name: IMPLEMENT_X.into(),
                    desc: None,
                    expect: 10 * MINUTE,
                },
                &g,
            )
            .unwrap();
        let stop = listing_stop("session-one", "prompt-1", 1000, vec![subagent()]);
        assert_eq!(
            turns.answer(&author, 1, &stop, true, &g).unwrap().verdict,
            WireVerdict::Park
        );
        assert_eq!(
            rows(&mut turns, &author, &g),
            (
                None,
                format!("{IMPLEMENT_X} · AGE"),
                format!("⌛ AGE · {IMPLEMENT_X}")
            ),
            "running"
        );
        let stopped_before = turns.state(&author).unwrap().stopped.clone();
        assert!(stopped_before.is_some());

        let parks = child_stop(
            "session-one",
            "x1",
            childs_turn,
            Some(2000),
            vec![subagent(), shell()],
        );
        recorded(&mut turns, &author, &parks, &unfolded);
        let parked = (
            Some(rests_on.to_string()),
            format!("{IMPLEMENT_X} · {rests_on} · AGE"),
            format!("⌛ AGE · {IMPLEMENT_X} · {rests_on}"),
        );
        assert_eq!(rows(&mut turns, &author, &g), parked);
        assert_eq!(
            turns.state(&author).unwrap().stopped,
            stopped_before,
            "a child's report is no Stop of the agent's"
        );
        let mut back = Turns::new(repo.path().to_path_buf());
        assert_eq!(rows(&mut back, &author, &g), parked, "after a restart");

        recorded(
            &mut turns,
            &author,
            &child_start("session-one", "x1", Some(2000)),
            &unfolded,
        );
        let unsettled = (
            Some("may be running again".to_string()),
            format!("{IMPLEMENT_X} · may be running again · AGE"),
            format!("⌛ AGE · {IMPLEMENT_X} · may be running again"),
        );
        assert_eq!(rows(&mut turns, &author, &g), unsettled);
        let mut back = Turns::new(repo.path().to_path_buf());
        assert_eq!(rows(&mut back, &author, &g), unsettled, "after a restart");

        let other = child_stop("session-two", "x1", "prompt-1", Some(3000), vec![]);
        assert_eq!(
            turns.answer(&author, 9, &other, true, &unfolded),
            Some(Frame::bare(WireVerdict::Silent {
                why: SilentReason::StaleBinding
            })),
            "another session's subagent"
        );
        assert_eq!(rows(&mut turns, &author, &g), unsettled);

        let ends = child_stop(
            "session-one",
            "x1",
            "prompt-1",
            Some(3000),
            vec![subagent()],
        );
        recorded(&mut turns, &author, &ends, &unfolded);
        assert!(turns.projection(&author, &g).attended.is_empty());
    }
}

/// A turn record as the last build before listings were remembered wrote
/// it, read from disk by the monitor: the declaration is still attended,
/// as a task running. It names no kind, so it keeps the rule it was bound
/// by: its subagent's stop, which still lists it, leaves it attended with
/// nothing to rest on, and a listing without it ends it.
#[test]
fn a_turn_state_written_before_listings_were_remembered_is_kept() {
    const OLD: &str = r#"{"binding":"session-one","attendances":[{"work":{"Declared":{"name":"Implement X","task":"x1"}},"desc":"Implement X","started":1000000,"since":1000000,"expect":600000,"check_in":"Armed"}],"repeat":null,"outstanding":null,"outstanding_episode_broken":false,"resolved":null,"next_seq":3,"received":[],"unwatched":null,"stopped":{"turn":"prompt-1","position":40,"at":1000000}}"#;
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let dir = crate::agent_store::agents_root(repo.path()).join("claude");
    super::place_stored(&dir, OLD);
    let placed = std::fs::read(crate::agent_store::state::path(&dir)).unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]).at(1_000_000 + MINUTE);
    let attended = turns.projection(&author, &g).attended;
    assert!(
        matches!(attended.as_slice(), [row] if row.task == IMPLEMENT_X && row.rests_on.is_none()),
        "{attended:?}"
    );
    assert_eq!(
        std::fs::read(crate::agent_store::state::path(&dir)).unwrap(),
        placed,
        "reading it rewrites nothing"
    );
    let stops = child_stop(
        "session-one",
        "x1",
        "prompt-1",
        Some(2_000_000),
        vec![
            listed_task("x1", "subagent", IMPLEMENT_X),
            listed_task("s1", "shell", "Run the mutation checks"),
        ],
    );
    recorded(&mut turns, &author, &stops, &g);
    let attended = turns.projection(&author, &g).attended;
    assert!(
        matches!(attended.as_slice(), [row] if row.rests_on.is_none()),
        "{attended:?}"
    );
    let gone = child_stop(
        "session-one",
        "b1",
        "prompt-1",
        Some(2_000_100),
        vec![listed_task("s1", "shell", "Run the mutation checks")],
    );
    recorded(&mut turns, &author, &gone, &g);
    assert!(turns.projection(&author, &g).attended.is_empty());
}

/// A monitor restarted under a parked agent is handed the agent's Stop
/// again as a first report, stamped with its hook's original time. Here
/// that Stop came while the declared subagent was away, so it does not
/// list it; the subagent has since stopped and its resume could not be
/// ordered, leaving it unsettled since its stop's time. The replayed
/// Stop is from before that barrier and is no resume: it leaves the
/// barrier as it was. The subagent's later stop with nothing left then
/// ends the attendance, and the parked Stop is handed the work it quieted.
#[test]
fn a_stop_replayed_to_a_new_monitor_keeps_an_unsettled_barrier() {
    use clank_core::turn_policy::Phase;
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let owed = [message("7")];
    let g = gathered(repo.path(), "claude", &owed);
    let unfolded = Gathered::of(repo.path(), &author, None);
    let mut turns = Turns::new(repo.path().to_path_buf());
    let first = turns
        .answer(
            &author,
            1,
            &stop(Tool::Claude, "session-one", None),
            true,
            &g,
        )
        .unwrap();
    let presentation = first.presentation().expect("the owed message").clone();
    assert!(
        turns
            .result(&author, 1, TurnResult::Delivered { presentation }, &g)
            .unwrap()
            .is_some()
    );
    turns
        .attend(
            &author,
            AttendRequest::Declare {
                session: sid("session-one"),
                name: IMPLEMENT_X.into(),
                desc: None,
                expect: 10 * MINUTE,
            },
            &g,
        )
        .unwrap();
    let subagent = || listed_task("x1", "subagent", IMPLEMENT_X);
    let shell = || listed_task("s1", "shell", "Run the mutation checks");
    let binds = listing_stop("session-one", "prompt-1", 500, vec![subagent()]);
    assert_eq!(
        turns.answer(&author, 2, &binds, true, &g).unwrap().verdict,
        WireVerdict::Park
    );
    let parked_stop = listing_stop("session-one", "prompt-2", 1800, vec![shell()]);
    assert_eq!(
        turns
            .answer(&author, 3, &parked_stop, true, &g)
            .unwrap()
            .verdict,
        WireVerdict::Park
    );
    let parks = child_stop(
        "session-one",
        "x1",
        "prompt-2",
        Some(2000),
        vec![subagent(), shell()],
    );
    recorded(&mut turns, &author, &parks, &unfolded);
    recorded(
        &mut turns,
        &author,
        &child_start("session-one", "x1", Some(2000)),
        &unfolded,
    );
    let phase = |turns: &Turns| {
        turns.state(&author).unwrap().attendances[0]
            .phase()
            .cloned()
    };
    let unsettled = Some(Phase::Unsettled { since: Some(2000) });
    assert_eq!(phase(&turns), unsettled);

    let mut restarted = Turns::new(repo.path().to_path_buf());
    assert_eq!(
        restarted
            .answer(&author, 3, &parked_stop, true, &g)
            .unwrap()
            .verdict,
        WireVerdict::Park,
        "still attended"
    );
    assert_eq!(
        phase(&restarted),
        unsettled,
        "a Stop from before the barrier is no resume"
    );

    let ends = child_stop(
        "session-one",
        "x1",
        "prompt-2",
        Some(3000),
        vec![subagent()],
    );
    recorded(&mut restarted, &author, &ends, &unfolded);
    assert!(restarted.projection(&author, &g).attended.is_empty());
    let woke = restarted
        .answer(&author, 3, &parked_stop, false, &g)
        .unwrap();
    assert!(
        woke.rendered
            .as_deref()
            .is_some_and(|t| t.contains("message: 7")),
        "{woke:?}"
    );
}

/// The question a Claude agent in `session` asks in prompt `p1`.
fn asked_in(session: &str) -> super::super::question_state::Observation {
    super::super::question_state::Observation::Asked {
        key: super::super::question_state::Key {
            session: session.into(),
            prompt: "p1".into(),
            tool_use: "t1".into(),
        },
        header: "Which?".into(),
        input: "h".into(),
    }
}

/// A monitor holding custody of a session from before a rebind persists
/// its turn record after it: the stale patch is refused, the new binding
/// stands, and what is known of the new session stays reset.
#[test]
fn a_stale_turn_record_restores_no_binding_and_no_old_state() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let dir = crate::agent_store::agents_root(repo.path()).join("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let before_rebind = gathered(repo.path(), "claude", &[]);
    turns
        .attend(
            &author,
            run_request("session-one", "test run", this_process()),
            &before_rebind,
        )
        .unwrap();
    super::super::question_state::observe(&dir, [asked_in("session-one")]);
    assert!(super::stored_record(&dir).is_some());

    crate::agent_store::bind_session_to_agent(
        repo.path(),
        &author,
        Tool::Claude,
        &sid("session-two"),
    )
    .unwrap();
    let rebound = std::fs::read(crate::agent_store::state::path(&dir)).unwrap();

    let refused = turns
        .attend(
            &author,
            run_request("session-one", "another run", this_process()),
            &before_rebind,
        )
        .expect_err("a stale session's record is not written");
    assert!(refused.contains("no longer holds the label"), "{refused}");
    turns.answer(
        &author,
        3,
        &stop(Tool::Claude, "session-one", None),
        true,
        &before_rebind,
    );
    assert_eq!(
        std::fs::read(crate::agent_store::state::path(&dir)).unwrap(),
        rebound,
        "nothing of the stale session was written"
    );
    assert_eq!(
        crate::agent_store::binding_in(&dir).unwrap().unwrap().id,
        sid("session-two"),
        "the new binding stands"
    );
    assert_eq!(super::stored_record(&dir), None, "its turn record is reset");
    assert!(
        super::super::question_state::asking(&dir, "session-two").is_none(),
        "its questions are reset"
    );
}

/// A question update and the monitor's turn record each land between the
/// other's computing its change and committing it: both survive, since
/// each writer reloads the document under the lock and patches its own
/// part.
#[test]
fn a_question_update_and_a_turn_record_landing_together_both_survive() {
    let repo = repo_with("claude", Tool::Claude, "session-one");
    let author = label("claude");
    let dir = crate::agent_store::agents_root(repo.path()).join("claude");
    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);

    let asking = dir.clone();
    crate::agent_store::state::tests::interleave(move || {
        super::super::question_state::observe(&asking, [asked_in("session-one")])
    });
    turns
        .attend(
            &author,
            run_request("session-one", "test run", this_process()),
            &g,
        )
        .unwrap();
    assert!(
        super::super::question_state::asking(&dir, "session-one").is_some(),
        "the question landed inside the turn record's write, and stands"
    );
    let attended = |dir: &Path| {
        super::load_stored(dir)
            .map(|r| r.attendances.len())
            .unwrap_or(0)
    };
    assert_eq!(attended(&dir), 1, "and so does the turn record");

    let monitor = repo.path().to_path_buf();
    crate::agent_store::state::tests::interleave(move || {
        let g = gathered(&monitor, "claude", &[]);
        Turns::new(monitor.clone())
            .attend(
                &label("claude"),
                AttendRequest::Declare {
                    session: sid("session-one"),
                    name: IMPLEMENT_X.into(),
                    desc: None,
                    expect: 10 * MINUTE,
                },
                &g,
            )
            .unwrap();
    });
    super::super::question_state::observe(
        &dir,
        [super::super::question_state::Observation::TurnOver {
            session: "session-one".into(),
            prompt: "p1".into(),
        }],
    );
    assert!(
        super::super::question_state::asking(&dir, "session-one").is_none(),
        "the question's end stands"
    );
    assert_eq!(
        attended(&dir),
        2,
        "the turn record that landed inside the question's write stands"
    );
}

/// A fresh agent, bound and with every runtime part written by its own
/// writer, keeps exactly its configuration, its state and its history in
/// its directory, and names its session once.
#[test]
fn a_fresh_agent_keeps_exactly_its_files_and_names_its_session_once() {
    const SESSION: &str = "0f3e5c2a-1b4d-4e6f-8a9b-0c1d2e3f4a5b";
    let repo = repo_with("claude", Tool::Claude, SESSION);
    let author = label("claude");
    let dir = crate::agent_store::agents_root(repo.path()).join("claude");
    let session = sid(SESSION);
    let permit = crate::upgrade::writing().unwrap();

    let mut turns = Turns::new(repo.path().to_path_buf());
    let g = gathered(repo.path(), "claude", &[]);
    turns
        .attend(
            &author,
            run_request(SESSION, "test run", this_process()),
            &g,
        )
        .unwrap();
    super::super::question_state::observe(&dir, [asked_in(SESSION)]);
    crate::agent_store::told_of_an_outage(repo.path(), &author, SESSION);
    let guard = crate::agent_store::hold_state(repo.path(), &author).unwrap();
    assert!(
        super::super::presentation::receive(
            &guard,
            Tool::Claude,
            SESSION,
            &["item".into()],
            9,
            &permit
        )
        .unwrap()
    );
    drop(guard);
    crate::cli::recovery::store_issued(&dir, 4).unwrap();
    assert!(
        crate::cli::ledger::store(
            &dir,
            &[(
                "item".to_string(),
                crate::cli::ledger::Obligation::Owed {
                    owed_since: crate::cli::ledger::Since::At(1)
                }
            )]
            .into()
        )
        .unwrap()
    );
    assert!(crate::cli::agent_state::store(
        &dir,
        &session,
        &crate::cli::agent_state::AgentState {
            monitor: crate::cli::agent_state::Observer::me(),
            activity: crate::cli::agent_state::Activity::Idle,
            since: 0,
            reachability: Default::default(),
            owed: None,
            nudge: crate::cli::agent_state::Nudge::Nothing,
            cannot_resume: None,
            attending: Vec::new(),
            asking: None,
            repeated: None,
        },
        &permit,
    ));
    crate::cli::nudge_log::append(
        &dir,
        &crate::cli::nudge_log::Record {
            at: 1,
            attempt: crate::cli::nudge_log::manual_attempt(),
            trigger: crate::cli::nudge_log::Trigger::Manual,
            text: "go on".into(),
            outcome: crate::cli::nudge_log::Outcome::Submitted,
        },
    )
    .unwrap();

    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["config.json", "nudges.jsonl", "state.json"]);
    let state = std::fs::read_to_string(crate::agent_store::state::path(&dir)).unwrap();
    for part in ["turn", "questions", "delivered", "projection", "outage"] {
        assert!(
            crate::agent_store::state::tests::raw(&dir)["bound"]
                .get(part)
                .is_some(),
            "{part}: {state}"
        );
    }
    assert_eq!(state.matches(SESSION).count(), 1, "{state}");
    let config = std::fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(!config.contains(SESSION), "{config}");
}
