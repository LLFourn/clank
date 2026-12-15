use super::*;
use crate::agent_env::Stated;
use crate::agent_store::binding_matches;
use crate::cli::teams_config::{AgentDescription, RosterRole};
use clank_core::{AutoMode, SessionId};
use serde_json::json;

const ARM: &str = clank_core::harness::grok::ARM_WAIT;

/// The wait a continuation asks for, parsed as Grok would run it.
fn armed_wait(continuation: &str) -> super::super::WaitArgs {
    use clap::Parser;
    let command = continuation.split('`').nth(1).expect("a quoted command");
    let argv: Vec<&str> = command.split_whitespace().collect();
    match crate::cli::command::Cli::try_parse_from(argv)
        .unwrap()
        .command
    {
        crate::cli::command::Command::Wait(w) => w.wait,
        _ => panic!("{command} is not a wait"),
    }
}

/// An unanswered Stop arms its wait without asking about policy, so the
/// wait it arms is where auto-off is honoured: with auto off, whether off
/// at the Stop or switched off before the wait starts, it neither waits
/// automatically nor falls through to a manual wait that would deliver.
/// Inside the session a bare wait is that wait whoever typed it, and a
/// legacy `--automatic` changes nothing; outside it a wait is manual.
#[test]
fn an_armed_wait_under_auto_off_is_quiet_not_manual() {
    use super::super::wait::{Route, route};
    let (_temp, repo, label, session, env) = fixture();
    handle(
        &input(&repo, &session, "session_start", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    let (out, _) = wire(&crate::cli::turn_wire::Frame::bare(
        WireVerdict::Unanswered {
            why: "the monitor has not answered".into(),
        },
    ));
    let reason = serde_json::from_str::<serde_json::Value>(&out.expect("a continuation")).unwrap()
        ["reason"]
        .as_str()
        .unwrap()
        .to_string();
    let armed = armed_wait(&reason);
    let legacy = armed_wait("`clank wait --automatic`");
    assert!(!armed.automatic, "{reason}");
    for args in [&armed, &legacy] {
        assert!(matches!(route(args, &env).unwrap(), Route::Automatic(..)));
    }
    crate::agent_store::set_auto_mode(&repo, &label, AutoMode::Off).unwrap();
    for args in [&armed, &legacy] {
        assert!(matches!(route(args, &env).unwrap(), Route::Quiet));
    }
    let outside = Stated::saying(&[]).at(&repo, &repo);
    for args in [&armed, &legacy] {
        assert!(matches!(route(args, &outside).unwrap(), Route::Manual));
    }
    let mut explicit = armed_wait("`clank wait --peek`");
    assert!(matches!(route(&explicit, &env).unwrap(), Route::Manual));
    explicit.peek = false;
    explicit.die_with_owner = true;
    assert!(matches!(route(&explicit, &env).unwrap(), Route::Manual));
    explicit.die_with_owner = false;
    explicit.r#for = Some(crate::cli::WaitFor::Commit);
    assert!(matches!(route(&explicit, &env).unwrap(), Route::Manual));
}

#[test]
fn routing_time_consumes_the_handoff_budget_instead_of_extending_it() {
    let (_temp, repo, _, session, _) = fixture();
    let routed = report(input(&repo, &session, "stop", json!([])), 100, false);
    assert_eq!(
        routed.deadline(),
        Some(100 + HANDOFF_BUDGET.as_millis() as u64)
    );
    let elapsed = std::time::Duration::from_secs(3);
    assert_eq!(remaining_budget(elapsed) + elapsed, HANDOFF_BUDGET);
    assert_eq!(
        remaining_budget(HANDOFF_BUDGET * 2),
        std::time::Duration::ZERO
    );
}

/// A notice continued the turn but asked for no wait. On recovery the
/// first continuation asks for one; only its genuine arm continuation is
/// quiet. A registered wait always wins, including during outage recovery.
#[test]
fn an_outage_continuation_still_arms_a_wait_when_the_monitor_recovers() {
    let (_temp, repo, label, session, env) = fixture();
    handle(
        &input(&repo, &session, "session_start", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    // Legacy releases could emit an outage continuation without asking for a wait.
    crate::agent_store::told_of_an_outage(&repo, &label, session.as_str());
    let mut continuation = input(&repo, &session, "stop", json!([]));
    continuation.stop_hook_active = true;
    assert_eq!(handle_with(&continuation, &repo, &env, true).unwrap(), None);
    assert_eq!(
        handle(&continuation, &repo, &env).unwrap(),
        Some(ARM.to_string())
    );
    // The monitor resolves the legacy marker before clearing it.
    assert_eq!(
        crate::agent_store::outage_served(&repo, &label, &session).unwrap(),
        crate::agent_store::OutageServed::Cleared
    );
    assert_eq!(
        handle(&continuation, &repo, &env).unwrap(),
        None,
        "a genuine arm continuation cannot duplicate a still-starting or failed wait"
    );
}

/// A native event as Grok is answered while the monitor does (`true`) or
/// does not hold a registration of the session's wait: routed here,
/// decided by the monitor's own rule, framed on Grok's wire. The reason
/// the Stop is blocked with, if it is.
fn handle_with(
    input: &Input,
    repo: &Path,
    env: &dyn Ambient,
    wait_registered: bool,
) -> Result<Option<String>> {
    let Some(label) = route(input, repo, env)? else {
        return Ok(None);
    };
    let g = crate::cli::turn_custody::Gathered::of(repo, &label, None).waiting(wait_registered);
    let frame = crate::cli::turn_custody::frame_of(
        g.handoff_verdict(Tool::Grok, &input.session_id, input.stop_hook_active),
        Tool::Grok,
    );
    Ok(wire(&frame).0.map(|out| {
        let block: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(block["decision"], "block");
        block["reason"].as_str().unwrap().to_string()
    }))
}

fn handle(input: &Input, repo: &Path, env: &dyn Ambient) -> Result<Option<String>> {
    handle_with(input, repo, env, false)
}

fn fixture() -> (tempfile::TempDir, PathBuf, AgentLabel, SessionId, Stated) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap();
    crate::test_git::init(&repo);
    let label = AgentLabel::parse("grok").unwrap();
    crate::cli::agent::add_repo_roster_agent(
        &repo,
        &label,
        AgentDescription {
            tool: Tool::Grok,
            launch: None,
            initial_prompt: None,
        },
        RosterRole::Master,
    )
    .unwrap();
    crate::agent_store::set_auto_mode(&repo, &label, AutoMode::On).unwrap();
    let session = SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
    let env = Stated::saying(&[
        ("CLANK_AGENT", "grok"),
        ("GROK_SESSION_ID", session.as_str()),
    ])
    .at(&repo, &repo);
    (temp, repo, label, session, env)
}

fn input(repo: &Path, session: &SessionId, event: &str, tasks: serde_json::Value) -> Input {
    serde_json::from_value(json!({"hookEventName":event, "sessionId":session,
        "cwd":repo, "reason":"end_turn", "backgroundTasks":tasks}))
    .unwrap()
}

/// The waiter is never read from the task list: a listed running `clank
/// wait` and an absent `backgroundTasks` decide the same. Only the monitor's
/// registration of the wait says it runs, and the continuation of the turn
/// asked to arm one treats its not-yet-registered wait as pending.
#[test]
fn the_waiter_is_the_monitors_registration_never_a_task_list() {
    let (_temp, repo, label, session, env) = fixture();
    handle(
        &input(&repo, &session, "session_start", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    assert!(binding_matches(&repo, &label, Tool::Grok, session.as_str()));
    let listed = input(
        &repo,
        &session,
        "stop",
        json!([{"type": "shell", "status": "running", "command": "clank wait"}]),
    );
    let bare: Input = serde_json::from_value(json!({"hookEventName": "stop",
        "sessionId": session, "cwd": repo, "reason": "end_turn"}))
    .unwrap();
    for stop in [&listed, &bare] {
        assert_eq!(handle(stop, &repo, &env).unwrap(), Some(ARM.to_string()));
        assert_eq!(handle_with(stop, &repo, &env, true).unwrap(), None);
    }
    let mut continued = bare;
    continued.stop_hook_active = true;
    assert_eq!(
        handle(&continued, &repo, &env).unwrap(),
        None,
        "a wait just armed may not have registered yet; a failed one must not loop"
    );
}

/// A native Stop reports Grok's `backgroundTasks` as sent, for the monitor
/// to resolve and end declarations by: an omitted field is no listing, and
/// an empty one says nothing runs.
#[test]
fn a_stop_reports_its_native_listing_and_an_omitted_one_as_none() {
    let (_temp, repo, _, session, _) = fixture();
    let subagent = json!({"id": "g1", "type": "subagent", "status": "running",
        "description": "sleeper", "agentType": "explore"});
    let tasks = |stop: Input| match report(stop, 7, false) {
        Report::Handoff {
            tasks,
            hook_started: Some(7),
            ..
        } => tasks,
        other => panic!("{other:?}"),
    };
    let listed = tasks(input(&repo, &session, "stop", json!([subagent.clone()])));
    let TaskSnapshot::Known(listed) = listed else {
        panic!("{listed:?}")
    };
    let [task] = listed.as_slice() else {
        panic!("{listed:?}")
    };
    assert_eq!(task.id.as_deref(), Some("g1"));
    assert_eq!(task.description.as_deref(), Some("sleeper"));
    assert_eq!(task.raw, subagent, "kept as sent");
    assert_eq!(
        tasks(input(&repo, &session, "stop", json!([]))),
        TaskSnapshot::Known(vec![])
    );
    let bare: Input = serde_json::from_value(json!({"hookEventName": "stop",
        "sessionId": session, "cwd": repo, "reason": "end_turn"}))
    .unwrap();
    assert_eq!(tasks(bare), TaskSnapshot::Unavailable);
}

/// A Grok start binds its session only while it is unbound: a session
/// already bound keeps its label whatever `CLANK_AGENT` it inherited.
#[test]
fn a_start_never_moves_a_bound_session() {
    let (_temp, repo, label, session, _) = fixture();
    let other = AgentLabel::parse("other").unwrap();
    crate::agent_store::bind_session_to_agent(&repo, &other, Tool::Grok, &session).unwrap();
    let env = Stated::saying(&[("CLANK_AGENT", label.as_str())]).at(&repo, &repo);
    handle(
        &input(&repo, &session, "session_start", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    assert!(binding_matches(&repo, &other, Tool::Grok, session.as_str()));
    assert!(!binding_matches(
        &repo,
        &label,
        Tool::Grok,
        session.as_str()
    ));
}

#[test]
fn lifecycle_cannot_release_a_replacement_and_respects_manual_mode() {
    let (_temp, repo, label, session, env) = fixture();
    handle(
        &input(&repo, &session, "session_start", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    crate::agent_store::update_agent_config(&repo, &label, |cfg| {
        cfg.auto_mode = Some(AutoMode::Off)
    })
    .unwrap();
    assert_eq!(
        handle(&input(&repo, &session, "stop", json!([])), &repo, &env).unwrap(),
        None
    );
    let successor = SessionId::parse("22222222-2222-4222-8222-222222222222").unwrap();
    crate::agent_store::bind_session_to_agent(&repo, &label, Tool::Grok, &successor).unwrap();
    handle(
        &input(&repo, &session, "session_end", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    assert!(binding_matches(
        &repo,
        &label,
        Tool::Grok,
        successor.as_str()
    ));
    assert_eq!(
        handle(&input(&repo, &session, "stop", json!([])), &repo, &env).unwrap(),
        None
    );
    handle(
        &input(&repo, &successor, "session_end", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    assert!(!binding_matches(
        &repo,
        &label,
        Tool::Grok,
        successor.as_str()
    ));
}

#[test]
fn automatic_wait_accepts_same_repo_and_rejects_other_repo_or_stale_session() {
    let (_temp, repo, label, session, env) = fixture();
    handle(
        &input(&repo, &session, "session_start", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    let mut args = super::super::WaitArgs {
        repo: None,
        author: None,
        die_with_owner: false,
        deliver_to_session: None,
        turn_end: false,
        automatic: false,
        json: false,
        events: vec![],
        r#for: None,
        peek: false,
        no_cache: false,
    };
    let automatic = |args: &super::super::WaitArgs, env: &Stated| {
        super::super::wait::route(args, env).map(|route| match route {
            super::super::wait::Route::Automatic(repo, ..) => Some(repo),
            _ => None,
        })
    };
    assert!(automatic(&args, &env).unwrap().is_some());
    args.repo = Some(repo.join("."));
    assert!(automatic(&args, &env).unwrap().is_some());
    let (_other, other, _, _, _) = fixture();
    args.repo = Some(other);
    assert!(automatic(&args, &env).is_err());
    args.repo = None;
    let nested = repo.join("docs/deep");
    std::fs::create_dir_all(&nested).unwrap();
    let in_subdir = Stated::saying(&[
        ("CLANK_AGENT", "grok"),
        ("GROK_SESSION_ID", session.as_str()),
    ])
    .at(&repo, &nested);
    assert_eq!(
        automatic(&args, &in_subdir).unwrap(),
        Some(repo.clone()),
        "from a subdirectory"
    );
    crate::agent_store::release_binding(&repo, &label, &session).unwrap();
    assert!(automatic(&args, &env).is_err());
}

/// A native Grok session working in a subdirectory of its repo is that
/// repo's: the hook resolves and validates its cwd by the worktree that
/// holds it, an explicit `--repo` stays exact, and a repo that does not
/// hold the session's cwd is still refused.
#[test]
fn a_session_in_a_subdirectory_is_its_repos() {
    let (_temp, repo, label, session, env) = fixture();
    let nested = repo.join("docs/split-backup/formal");
    std::fs::create_dir_all(&nested).unwrap();
    assert_eq!(hook_repo(None, &nested).unwrap(), repo);
    assert_eq!(hook_repo(Some(&nested), &nested).unwrap(), nested);
    handle(
        &input(&nested, &session, "session_start", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    assert!(binding_matches(&repo, &label, Tool::Grok, session.as_str()));
    let stop = input(&nested, &session, "stop", json!([]));
    assert_eq!(handle(&stop, &repo, &env).unwrap(), Some(ARM.to_string()));

    let (_other, elsewhere, ..) = fixture();
    assert!(
        handle(&stop, &elsewhere, &env).is_err(),
        "not the repo holding its cwd"
    );
}

/// The monitor's answer on Grok's wire: a request for the wait blocks the
/// Stop with the monitor's own reason, a diagnostic goes to stderr naming
/// the manual way out, and a silence says nothing.
#[test]
fn the_wire_frames_what_the_monitor_said() {
    let (out, err) = wire(&Frame::text(WireVerdict::Notify, ARM.to_string()));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out.unwrap()).unwrap(),
        json!({"decision": "block", "reason": ARM})
    );
    assert_eq!(err, None);
    let (out, err) = wire(&Frame::bare(WireVerdict::Diagnostic {
        message: "no role".into(),
    }));
    assert_eq!(out, None);
    assert!(err.unwrap().contains("no role"));
    assert_eq!(
        wire(&Frame::bare(WireVerdict::Silent {
            why: clank_core::SilentReason::WaitArmed
        })),
        (None, None)
    );
}

/// A request for the wait that was in transit while the label was rebound
/// reaches the old session as nothing: the binding is checked again once
/// the monitor's answer is in, as it is written out.
#[test]
fn an_answer_overtaken_by_a_rebind_reaches_the_old_session_as_nothing() {
    let (_temp, repo, label, session, env) = fixture();
    handle(
        &input(&repo, &session, "session_start", json!([])),
        &repo,
        &env,
    )
    .unwrap();
    let asked = || Frame::text(WireVerdict::Notify, ARM.to_string());
    let successor = SessionId::parse("22222222-2222-4222-8222-222222222222").unwrap();
    crate::agent_store::bind_session_to_agent(&repo, &label, Tool::Grok, &successor).unwrap();
    let frame = still_bound(&repo, &label, session.as_str(), asked());
    assert_eq!(wire(&frame), (None, None), "no block, no arm: {frame:?}");
    let answered = still_bound(&repo, &label, successor.as_str(), asked());
    assert!(
        wire(&answered).0.is_some(),
        "the session holding the label is answered"
    );
}

/// A check-in handed to Grok's Stop blocks it with its text, as a request
/// for the wait does.
#[test]
fn a_check_in_blocks_groks_stop_with_its_text() {
    let frame = Frame::text(
        WireVerdict::Deliver {
            presentation: clank_core::turn_policy::PresentationId {
                session: SessionId::parse("22222222-2222-4222-8222-222222222222").unwrap(),
                seq: 1,
            },
        },
        "clank check-in: declared work".to_string(),
    );
    let (out, err) = wire(&frame);
    assert_eq!(err, None);
    let block: serde_json::Value = serde_json::from_str(&out.expect("a decision")).unwrap();
    assert_eq!(block["decision"], "block");
    assert_eq!(block["reason"], "clank check-in: declared work");
}

/// Carrier outage diagnostics reach Grok's stderr without a block decision
/// or any pending work in their output.
#[tokio::test(start_paused = true)]
async fn the_childs_outage_diagnostics_do_not_block_groks_stop() {
    use crate::cli::turn_child::tests::{handoff, newer, no_binary, unserved};
    for (attempt, says) in [
        (
            no_binary as fn() -> crate::cli::monitor::Attempt,
            "starting one failed: no binary",
        ),
        (newer, "the monitor speaks a newer protocol"),
    ] {
        let [frame] = unserved(&handoff(), attempt)
            .await
            .try_into()
            .expect("one frame");
        assert!(frame.presentation().is_none(), "{frame:?}");
        let (out, err) = wire(&frame);
        assert!(out.is_none());
        let reason = err.expect("transport diagnostic");
        assert!(reason.contains(says), "{reason}");
        assert!(!reason.contains("scheduled work"), "{reason}");
    }
}

/// The child's ordinary diagnostic still blocks nothing on Grok's wire.
#[tokio::test]
async fn the_childs_diagnostic_still_blocks_nothing() {
    let frame = crate::cli::turn_child::tests::unparsed_frame().await;
    let (out, err) = wire(&frame);
    assert_eq!(out, None);
    assert!(err.is_some_and(|e| e.contains("did not parse")));
}

/// A handoff no monitor ever took asks for the wait before its hook stops
/// waiting, at the instant its report names: the carrier's last word comes
/// with margin enough for the hook to read it.
#[tokio::test(start_paused = true)]
async fn a_handoff_no_monitor_took_asks_for_its_wait_before_its_hook_gives_up() {
    use crate::cli::turn_child::tests::{handoff_by, no_binary, unserved, within};
    let began = tokio::time::Instant::now();
    let [frame] = unserved(&handoff_by(within(HANDOFF_BUDGET)), no_binary)
        .await
        .try_into()
        .expect("one frame");
    let spare = HANDOFF_BUDGET.saturating_sub(began.elapsed());
    assert!(
        spare >= std::time::Duration::from_secs(1),
        "the hook had {spare:?} of its wait left to read it in"
    );
    assert!(
        matches!(&frame.verdict, WireVerdict::Unanswered { why } if why.contains("monitor is unavailable")),
        "{frame:?}"
    );
    let (out, err) = wire(&frame);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out.expect("a decision")).unwrap(),
        json!({"decision": "block", "reason": ARM})
    );
    assert_eq!(err, None);
}
