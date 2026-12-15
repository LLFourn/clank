use super::*;

/// A payload recorded under `core/tests/fixtures/agy/`.
fn recorded(file: &str) -> serde_json::Value {
    let path = format!(
        "{}/../core/tests/fixtures/agy/{file}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

#[test]
fn each_recorded_event_takes_its_route() {
    for (file, want) in [
        ("session_start.json", Route::SessionStart),
        ("stop_turn_end.json", Route::TurnEnd),
        ("stop_background_running.json", Route::TurnEnd),
        ("stop_continued.json", Route::TurnEnd),
        ("stop_continuation_capped.json", Route::TurnEnd),
        ("stop_after_cap_user_message.json", Route::TurnEnd),
        ("pre_invocation.json", Route::Ignore),
        ("post_tool_use.json", Route::Ignore),
    ] {
        assert_eq!(route(&recorded(file).to_string()), Ok(want), "{file}");
    }
}

/// Synthetic, from the recorded Stop: a Stop the person cancelled, and a
/// subagent's, are no turn end of the agent's.
#[test]
fn a_cancelled_or_subagent_stop_is_left_alone() {
    let mut cancelled = recorded("stop_turn_end.json");
    cancelled["terminationReason"] = "USER_CANCELED".into();
    assert_eq!(route(&cancelled.to_string()), Ok(Route::Ignore));
    let mut child = recorded("stop_turn_end.json");
    child["rootConversationId"] = "11111111-1111-4111-8111-111111111111".into();
    assert_eq!(route(&child.to_string()), Ok(Route::Ignore));
}

#[test]
fn an_unreadable_payload_is_a_diagnostic() {
    assert!(route("not json").is_err());
    assert!(route(r#"{"hookEventName":"Stop"}"#).is_err());
}

/// The `clank wait` agy is asked to arm, run in a `run_command` of a
/// bound conversation under auto mode, is that conversation's automatic
/// wait: its session is the one agy exports, and its delivery is recorded
/// for it. Under auto off it is no wait at all, never a manual one, with
/// or without the legacy `--automatic`; as a hook's own child, or an
/// observer (`--for`), it is manual.
#[test]
fn a_bare_wait_in_an_agy_conversation_is_its_automatic_wait() {
    use super::super::wait::{Route, route};
    use crate::agent_env::Stated;
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap();
    crate::test_git::init(&repo);
    let label = AgentLabel::parse("sky").unwrap();
    crate::cli::agent::add_repo_roster_agent(
        &repo,
        &label,
        crate::cli::teams_config::AgentDescription {
            tool: Tool::Agy,
            launch: None,
            initial_prompt: None,
        },
        crate::cli::teams_config::RosterRole::Master,
    )
    .unwrap();
    crate::agent_store::set_auto_mode(&repo, &label, clank_core::AutoMode::On).unwrap();
    let session = clank_core::SessionId::parse("795158a8-a08a-4892-8567-a20f154479c0").unwrap();
    crate::agent_store::bind_session_to_agent(&repo, &label, Tool::Agy, &session).unwrap();
    let env = Stated::saying(&[(agy::SESSION_ENV, session.as_str())]).at(&repo, &repo);
    let mut args = {
        use clap::Parser;
        let command = agy::ARM_WAIT.split('`').nth(1).expect("a quoted command");
        match crate::cli::command::Cli::try_parse_from(command.split_whitespace())
            .unwrap()
            .command
        {
            crate::cli::command::Command::Wait(w) => w.wait,
            _ => panic!("{command} is not a wait"),
        }
    };
    let Route::Automatic(found, author, binding) = route(&args, &env).unwrap() else {
        panic!("a bare wait under auto on is automatic");
    };
    assert_eq!((found, author), (repo.clone(), label.clone()));
    assert_eq!(
        binding.holder().map(|h| (h.tool, h.session)),
        Some((Tool::Agy, session.as_str().to_string()))
    );
    args.die_with_owner = true;
    assert!(matches!(route(&args, &env).unwrap(), Route::Manual));
    args.die_with_owner = false;
    args.r#for = Some(crate::cli::WaitFor::Commit);
    assert!(matches!(route(&args, &env).unwrap(), Route::Manual));
    args.r#for = None;
    crate::agent_store::set_auto_mode(&repo, &label, clank_core::AutoMode::Off).unwrap();
    for legacy in [false, true] {
        args.automatic = legacy;
        assert!(
            matches!(route(&args, &env).unwrap(), Route::Quiet),
            "--automatic {legacy}"
        );
    }
}

/// agy's wire: a request for the wait or a check-in continues the Stop
/// with its text, an unanswered handoff asks for the wait in agy's words,
/// silence writes nothing, and a diagnostic goes to stderr.
#[test]
fn the_wire_frames_what_the_monitor_said_for_agy() {
    use super::super::turn_wire::{Frame, WireVerdict};
    let wire = |frame: &Frame| super::super::handoff_hook::wire(Tool::Agy, frame);
    assert_eq!(
        wire(&Frame::text(WireVerdict::Notify, "arm".into())),
        (Some(agy::decision("arm")), None)
    );
    assert_eq!(
        wire(&Frame::bare(WireVerdict::Unanswered { why: "late".into() })),
        (Some(agy::decision(agy::ARM_WAIT)), None)
    );
    assert_eq!(
        wire(&Frame::bare(WireVerdict::Silent {
            why: clank_core::SilentReason::WaitNeverRegistered
        })),
        (None, None)
    );
    let (out, err) = wire(&Frame::bare(WireVerdict::Diagnostic {
        message: "no roster".into(),
    }));
    assert_eq!(out, None);
    assert!(err.is_some_and(|e| e.contains("no roster")));
}
