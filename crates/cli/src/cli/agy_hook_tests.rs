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
