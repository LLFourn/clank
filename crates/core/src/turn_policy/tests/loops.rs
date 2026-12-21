use super::*;

fn a_loop() -> [OwedItem; 1] {
    [OwedItem {
        identity: "loop".into(),
        receipts: Vec::new(),
        recurring: true,
    }]
}

/// The loop, delivered and settled at one Stop: its repeat count and
/// whether it escalated.
fn loop_at_a_stop(st: &mut SessionState, f: &Facts<'_>) -> (u32, bool) {
    match verdict(st.step(Event::TurnEnd(report(Tool::Claude)), f)) {
        Verdict::Deliver {
            presentation,
            identities,
            repeat,
            escalated,
            notices,
        } => {
            assert_eq!(identities, vec!["loop".to_string()]);
            assert!(notices.is_empty(), "{notices:?}");
            committed(st.step(Event::Delivered(presentation), f));
            (repeat, escalated)
        }
        other => panic!("not the loop: {other:?}"),
    }
}

/// Every Stop of a loop agent with nothing else owed delivers the loop,
/// and running it twice past the escalation threshold commits no repeat
/// and escalates nothing.
#[test]
fn a_loop_is_delivered_at_every_stop_and_never_escalates() {
    let s = session();
    let lp = a_loop();
    let mut st = SessionState::new(s.clone());
    for _ in 0..2 * ESCALATE_AT {
        assert_eq!(loop_at_a_stop(&mut st, &facts(T0, &s, &lp)), (0, false));
    }
    assert_eq!(st.repeat, None);
}

/// Attendance is declared waiting: it holds the loop even before the loop
/// was ever shown, and its end lets the next Stop fire it.
#[test]
fn attendance_holds_a_loop_it_never_received_until_it_ends() {
    let s = session();
    let lp = a_loop();
    let mut st = SessionState::new(s.clone());
    attend_reply(st.step(declare(SUBAGENT_NAME), &facts(T0, &s, &lp)));
    assert_eq!(
        verdict(st.step(stop(), &facts(T0, &s, &lp))),
        Verdict::Park,
        "attending"
    );
    assert_eq!(
        st.recovery_quiet(&facts(T0, &s, &lp)),
        Some(Quiet::Attending)
    );
    attend_reply(st.step(
        Event::Attend(AttendRequest::Clear {
            session: s.clone(),
            which: Clearing::All,
        }),
        &facts(T0, &s, &lp),
    ));
    assert_eq!(loop_at_a_stop(&mut st, &facts(T0, &s, &lp)), (0, false));
}

/// A declaration past its expectation still holds the loop: its check-in
/// is delivered alone, the Stop after it parks, and only clearing it lets
/// the loop fire.
#[test]
fn a_declaration_past_its_check_in_still_holds_the_loop() {
    let s = session();
    let lp = a_loop();
    let mut st = SessionState::new(s.clone());
    attend_reply(st.step(declare(SUBAGENT_NAME), &facts(T0, &s, &lp)));
    let due = T0 + 10 * MINUTE;
    let (p, identities) = presented(verdict(st.step(stop(), &facts(due, &s, &lp))));
    assert!(identities.is_empty(), "the check-in alone: {identities:?}");
    committed(st.step(Event::Delivered(p), &facts(due, &s, &lp)));
    let later = due + 60 * MINUTE;
    assert_eq!(
        verdict(st.step(stop(), &facts(later, &s, &lp))),
        Verdict::Park,
        "a check-in is not the work ending"
    );
    attend_reply(st.step(
        Event::Attend(AttendRequest::Clear {
            session: s.clone(),
            which: Clearing::All,
        }),
        &facts(later, &s, &lp),
    ));
    assert_eq!(loop_at_a_stop(&mut st, &facts(later, &s, &lp)), (0, false));
}

/// A run whose process lives on past its expectation holds the loop after
/// its check-in, as does one whose process cannot be seen; its process
/// being gone releases it.
#[test]
fn a_live_run_past_its_check_in_holds_the_loop_until_its_process_ends() {
    let s = session();
    let lp = a_loop();
    let mut st = SessionState::new(s.clone());
    attend_reply(st.step(run("test run", 41), &facts(T0, &s, &lp)));
    let due = T0 + 10 * MINUTE;
    let (p, identities) = presented(verdict(st.step(stop(), &facts(due, &s, &lp))));
    assert!(identities.is_empty(), "the check-in alone: {identities:?}");
    committed(st.step(Event::Delivered(p), &facts(due, &s, &lp)));
    let later = due + 60 * MINUTE;
    assert_eq!(
        verdict(st.step(stop(), &facts(later, &s, &lp))),
        Verdict::Park
    );
    let unseen = Facts {
        liveness: &UNSEEN,
        ..facts(later, &s, &lp)
    };
    assert_eq!(verdict(st.step(stop(), &unseen)), Verdict::Park);
    assert_eq!(
        loop_at_a_stop(&mut st, &dead(later, &s, &lp)),
        (0, false),
        "its process gone, before the monitor retires it"
    );
}

/// A run that ended on a harness that would not say so is told on its
/// own, and the loop follows at the next Stop.
#[test]
fn a_run_ended_notice_is_delivered_before_the_loop() {
    let s = session();
    let lp = a_loop();
    let mut st = SessionState::new(s.clone());
    attend_reply(st.step(run("test run", 41), &facts(T0, &s, &lp)));
    assert!(st.end_gone_runs(&DEAD, Tool::Codex));
    assert_eq!(
        verdict(st.step(stop(), &dead(T0, &s, &lp))),
        Verdict::Notify(vec![Notice::RunEnded {
            desc: "test run".into()
        }])
    );
    assert_eq!(loop_at_a_stop(&mut st, &dead(T0, &s, &lp)), (0, false));
}

/// A session starting is not a yield: its catch-up carries no loop.
#[test]
fn a_session_start_presents_no_loop() {
    let s = session();
    let lp = a_loop();
    let mut st = SessionState::new(s.clone());
    assert_eq!(
        verdict(st.step(Event::SessionStart(s.clone()), &facts(T0, &s, &lp))),
        Verdict::Park
    );
}

/// A hand-off harness's automatic wait carries the loop: the native Stop
/// asks for the wait, and the wait is handed the loop.
#[test]
fn a_hand_off_wait_carries_the_loop() {
    let s = session();
    let lp = a_loop();
    let mut st = SessionState::new(s.clone());
    assert_eq!(
        verdict(st.step(agy_stop(false, false, false), &facts(T0, &s, &lp))),
        Verdict::Notify(vec![Notice::ArmWait])
    );
    let (_, identities) = presented(verdict(
        st.step(Event::Waiting(s.clone()), &facts(T0, &s, &lp)),
    ));
    assert_eq!(identities, vec!["loop".to_string()]);
}

/// A person's command waiting for the idle prompt wins over the loop, and
/// auto mode off holds it.
#[test]
fn a_persons_command_and_auto_off_hold_the_loop() {
    let s = session();
    let lp = a_loop();
    let mut st = SessionState::new(s.clone());
    let waiting = Facts {
        user_command: true,
        ..facts(T0, &s, &lp)
    };
    assert_eq!(
        verdict(st.step(stop(), &waiting)),
        Verdict::Silent(SilentWhy::UserCommand)
    );
    let off = Facts {
        auto: Ok(AutoMode::Off),
        ..facts(T0, &s, &lp)
    };
    assert_eq!(
        verdict(st.step(stop(), &off)),
        Verdict::Silent(SilentWhy::AutoOff)
    );
    assert_eq!(loop_at_a_stop(&mut st, &facts(T0, &s, &lp)), (0, false));
}
