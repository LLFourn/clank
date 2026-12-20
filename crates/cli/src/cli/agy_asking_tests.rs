use super::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

const S: &str = "015c9604-b919-4071-bf89-2521380dafe0";

fn recorded(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/agy/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn records(name: &str) -> Vec<Value> {
    recorded(name)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn joined(lines: &[Value]) -> String {
    lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The fixture's pending call, at step 4.
fn call() -> Call {
    permission::pending_call(&recorded("transcript_permission_pending")).unwrap()
}

/// What each observation says, as `asked <step>` or `over <step>`.
fn said(evidence: &[Observation]) -> Vec<String> {
    evidence
        .iter()
        .map(|o| match o {
            Observation::Asked { key, .. } => {
                assert_eq!(
                    (key.session.as_str(), key.prompt.as_str()),
                    (S, "agy-permission")
                );
                format!("asked {}", key.tool_use)
            }
            Observation::Result { key } => format!("over {}", key.tool_use),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// The recorded call alone asks nothing; the dialog drawn showing it is
/// asked once, under the command's first line, however often it is drawn;
/// agy's record of its outcome ends it once.
#[test]
fn a_call_is_asked_once_drawn_and_over_once_recorded() {
    let pending = recorded("transcript_permission_pending");
    let settled = recorded("transcript_permission_settled");
    let mut asking = Asking::resumed(S, Vec::new());
    assert!(asking.recorded(&Record::of(Some(&pending))).is_empty());
    assert!(asking.unseen(&call()));
    let first: Vec<_> = asking.drawn(call()).into_iter().collect();
    assert_eq!(said(&first), ["asked 4"]);
    let Observation::Asked { header, .. } = &first[0] else {
        unreachable!()
    };
    assert_eq!(
        header,
        "agy asks to run `clank send --to discussion -m \"the `discussion` agent`"
    );
    assert!(!asking.unseen(&call()));
    assert_eq!(asking.drawn(call()), None);
    assert_eq!(
        said(&asking.recorded(&Record::of(Some(&settled)))),
        ["over 4"]
    );
    assert!(asking.recorded(&Record::of(Some(&settled))).is_empty());
}

/// A record that cannot be read, is empty, or is cut mid-rewrite to an
/// older call ends nothing, and a dialog drawn from such a record is the
/// same question.
#[test]
fn an_unobservable_record_ends_nothing() {
    let pending = recorded("transcript_permission_pending");
    let mut lines = records("transcript_permission_pending");
    let mut older = lines.pop().unwrap();
    older["step_index"] = 2.into();
    lines.truncate(2);
    lines.push(older);
    let cut = joined(&lines);
    let mut asking = Asking::resumed(S, Vec::new());
    asking.drawn(call());
    for record in [None, Some(""), Some(cut.as_str())] {
        assert!(
            asking.recorded(&Record::of(record)).is_empty(),
            "{record:?}"
        );
    }
    assert_eq!(asking.drawn(permission::pending_call(&cut).unwrap()), None);
    assert!(!asking.unseen(&call()));
    assert_eq!(
        said(&asking.recorded(&Record::of(Some(&pending)))),
        [] as [&str; 0]
    );
}

/// Only a newer call is another question; one drawn without an identity
/// is presentation.
#[test]
fn only_a_newer_call_is_another_question() {
    let question = Question::new(S, call());
    let at = |step| Call {
        step,
        command: call().command,
    };
    assert!(question.continues(None));
    assert!(question.continues(Some(&call())));
    assert!(question.continues(Some(&at(3))));
    assert!(!question.continues(Some(&at(5))));
}

/// A newer call replaces the question, but where the record no longer
/// holds the old call's step its outcome is unknown, so it is not over
/// until a record that holds it says so.
#[test]
fn a_replaced_question_ends_only_on_its_own_outcome() {
    let mut asking = Asking::resumed(S, Vec::new());
    asking.drawn(call());
    let mut newer = records("transcript_permission_pending").pop().unwrap();
    newer["step_index"] = 6.into();
    let alone = newer.to_string();
    assert!(asking.recorded(&Record::of(Some(&alone))).is_empty());
    let replaced = asking.drawn(permission::pending_call(&alone).unwrap());
    assert_eq!(said(&Vec::from_iter(replaced)), ["asked 6"]);
    let mut whole = records("transcript_permission_pending");
    whole.push(serde_json::json!({"step_index": 5, "type": "GENERIC", "status": "DONE"}));
    whole.push(newer);
    assert_eq!(
        said(&asking.recorded(&Record::of(Some(&joined(&whole))))),
        ["over 4"]
    );
}

/// Questions the asking state held when the watch began are read from the
/// record: one whose step holds its call stays asked until its outcome,
/// one whose step holds no call is over, and one the record does not reach
/// waits for a record that does.
#[test]
fn held_questions_are_ended_by_the_record() {
    let pending = recorded("transcript_permission_pending");
    let settled = recorded("transcript_permission_settled");
    let mut asking = Asking::resumed(S, vec![4, 3, 7]);
    assert!(asking.recorded(&Record::of(None)).is_empty());
    assert_eq!(
        said(&asking.recorded(&Record::of(Some(&pending)))),
        ["over 3"]
    );
    assert!(!asking.unseen(&call()));
    assert_eq!(asking.drawn(call()), None);
    assert_eq!(
        said(&asking.recorded(&Record::of(Some(&settled)))),
        ["over 4"]
    );
    let mut later = records("transcript_permission_settled");
    later.push(serde_json::json!({"step_index": 7, "type": "PLANNER_RESPONSE", "status": "DONE"}));
    assert_eq!(
        said(&asking.recorded(&Record::of(Some(&joined(&later))))),
        ["over 7"]
    );
}

/// The record is read from its end, whole records only.
#[test]
fn a_record_is_read_from_its_last_whole_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript_full.jsonl");
    assert_eq!(read_record(&path), None);
    let filler = format!("{{\"pad\":\"{}\"}}", "x".repeat(WINDOW as usize));
    std::fs::write(
        &path,
        format!(
            "{{\"before\":1}}\n{filler}\n{}",
            recorded("transcript_permission_pending")
        ),
    )
    .unwrap();
    let read = read_record(&path).unwrap();
    assert!(!read.contains("\"before\""));
    assert_eq!(permission::pending_call(&read), Some(call()));
}

/// The fixture's call at step 4, then its command's output, longer than
/// the window, at step 5, and the model's reply: a record whose window no
/// longer holds the call.
fn long_output(dir: &Path) -> PathBuf {
    let mut lines = records("transcript_permission_pending");
    lines.push(serde_json::json!({
        "step_index": 5, "type": "GENERIC", "status": "DONE",
        "content": "x".repeat(WINDOW as usize),
    }));
    lines.push(serde_json::json!({"step_index": 6, "type": "PLANNER_RESPONSE", "status": "DONE"}));
    let path = dir.join("transcript_full.jsonl");
    std::fs::write(
        &path,
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .unwrap();
    let window = Record::read(&path);
    assert!(!window.window().unwrap().contains("\"step_index\":4"));
    path
}

/// An asked call whose output pushed it out of the window is settled from
/// the whole record.
#[test]
fn an_outcome_past_the_window_settles_its_call() {
    let dir = tempfile::tempdir().unwrap();
    let path = long_output(dir.path());
    let mut asking = Asking::resumed(S, Vec::new());
    asking.drawn(call());
    assert_eq!(said(&asking.recorded(&Record::read(&path))), ["over 4"]);
}

/// A question the asking state held from before a restart, whose call and
/// outcome are both behind the window now, is settled from the whole
/// record; one that cannot be read is not.
#[test]
fn a_held_question_behind_the_window_is_settled_from_the_whole_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = long_output(dir.path());
    let mut asking = Asking::resumed(S, vec![4]);
    assert!(
        asking
            .recorded(&Record::read(&dir.path().join("gone.jsonl")))
            .is_empty()
    );
    assert_eq!(said(&asking.recorded(&Record::read(&path))), ["over 4"]);
}
