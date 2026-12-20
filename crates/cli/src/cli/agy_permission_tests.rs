use super::*;
use crate::cli::composer::{Composer, composer};
use clank_core::Tool;

/// A screen agy 1.6.1 drew, as `zellij action dump-screen --ansi` captured
/// it (tests/fixtures/agy_screens/1.6.1/CONDITIONS).
fn captured(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/agy_screens/1.6.1/{name}.ansi",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// A recorded agy transcript (tests/fixtures/agy/manifest.json).
fn recorded(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/agy/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn dialog(name: &str) -> Dialog {
    match seen(&captured(name)) {
        Seen::Permission(d) => d,
        other => panic!("{name}: {other:?}"),
    }
}

fn labels(d: &Dialog) -> Vec<String> {
    d.options.iter().map(|o| o.label.clone()).collect()
}

const EXACT: &str = "clank send --to discussion -m \"the `discussion` agent\nsecond line\"";

/// The command the long captures ask about, as its record holds it.
fn long_command() -> String {
    let lines: Vec<String> = (1..=25)
        .map(|i| format!("line {i} of the long note"))
        .collect();
    format!("clank send --to discussion -m \"{}\"", lines.join("\n"))
}

/// Every captured dialog, at both widths, is the permission dialog with
/// its options numbered from 1, the single-command ones offering the two
/// grants agy scopes to the command's prefix, the compound one only yes
/// and no.
#[test]
fn captured_dialogs_are_recognised_with_their_options() {
    let prefix_grants = [
        "Yes, run command",
        "Yes, and always allow in this conversation\nfor commands that start with 'clank'",
        "Yes, and always allow for commands that start\nwith 'clank' (Persist to settings.json)",
        "No, cancel",
    ];
    assert_eq!(labels(&dialog("50-permission-multiline")), prefix_grants);
    assert_eq!(labels(&dialog("50-permission-long")), prefix_grants);
    assert_eq!(
        labels(&dialog("120-permission-long")),
        [
            "Yes, run command",
            "Yes, and always allow in this conversation for commands that start with 'clank'",
            "Yes, and always allow for commands that start with 'clank' (Persist to settings.json)",
            "No, cancel",
        ]
    );
    assert_eq!(
        labels(&dialog("50-permission-compound")),
        ["Yes, run command", "No, cancel"]
    );
    for name in [
        "50-permission-exact",
        "120-permission-exact",
        "120-permission-long-arrowed",
    ] {
        let d = dialog(name);
        assert_eq!(d.options.len(), 4, "{name}");
        assert_eq!(
            d.options.iter().map(|o| o.digit).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
    }
}

/// A dialog covers the input, so clank's reader never takes it for an
/// input it may type into; once it is answered the input is back.
#[test]
fn the_composer_reads_a_dialog_as_no_input() {
    for name in [
        "50-permission-multiline",
        "50-permission-compound",
        "50-permission-exact",
        "50-permission-long",
        "120-permission-long",
        "120-permission-exact",
        "120-permission-long-arrowed",
    ] {
        assert_eq!(
            composer(Tool::Agy, &captured(name)),
            Composer::Unreadable,
            "{name}"
        );
    }
    for name in [
        "50-permission-after-run",
        "50-permission-after-cancel",
        "120-permission-after-run",
    ] {
        assert_eq!(seen(&captured(name)), Seen::Nothing, "{name}");
        assert_eq!(
            composer(Tool::Agy, &captured(name)),
            Composer::Empty,
            "{name}"
        );
    }
}

/// agy's own menus draw the same footer and ask nothing: the slash menu
/// and model picker are no dialog; the workspace-trust question is a
/// dialog clank does not answer. No ordinary screen is one.
#[test]
fn menus_are_no_dialog_and_other_questions_are_unrecognised() {
    for name in [
        "50-slash-popup",
        "50-model-picker",
        "50-fresh-idle",
        "50-running-empty-input",
        "120-task-panel-idle",
        "120-idle-after-turn",
    ] {
        assert_eq!(seen(&captured(name)), Seen::Nothing, "{name}");
    }
    match seen(&captured("50-trust-dialog")) {
        Seen::Unrecognised(text) => {
            assert!(text.contains("Do you trust the contents of this project?"))
        }
        other => panic!("{other:?}"),
    }
}

/// The long command at both widths: four of its lines drawn, the rest
/// folded, and agy's record holding it whole, so the question carries the
/// record's command and can be answered.
#[test]
fn a_folded_command_is_answerable_from_the_record_s_whole_command() {
    let command = long_command();
    assert_eq!(command.lines().count(), 25);
    for name in ["50-permission-long", "120-permission-long"] {
        let d = dialog(name);
        assert_eq!(d.hidden, Some(21), "{name}");
        let call = Call {
            step: 1,
            command: command.clone(),
        };
        let asked = ask(&d, Some(&call));
        assert_eq!(asked.refused, None, "{name}");
        assert_eq!(asked.command, command);
        assert_eq!(asked.step, Some(1));
        assert_eq!(asked.answers, [(Answer::Once, 1), (Answer::Cancel, 4)]);
        assert_eq!(asked.local.len(), 2);
    }
}

/// The folded dialog against records that do not match it: none, one line
/// short, a different opening, and the drawn rows alone. Each is shown
/// with what is drawn and refused.
#[test]
fn a_folded_command_without_its_record_is_refused() {
    let d = dialog("50-permission-long");
    let unrecorded = ask(&d, None);
    assert_eq!(unrecorded.refused, Some(UNRECORDED));
    assert!(unrecorded.answers.is_empty());
    assert!(unrecorded.command.contains("line 4 of the long note"));
    assert!(!unrecorded.command.contains("line 5"));
    let whole = long_command();
    let short = whole.replace("\nline 25 of the long note", "");
    let other = whole.replace("line 2 of", "line two of");
    let drawn = Call {
        step: 1,
        command: d.rows.join("\n"),
    };
    for command in [short, other] {
        let call = Call { step: 1, command };
        assert_eq!(ask(&d, Some(&call)).refused, Some(MISMATCHED));
    }
    assert_eq!(ask(&d, Some(&drawn)).refused, Some(MISMATCHED));
}

/// A command agy draws whole is answerable only against the same command
/// in its record.
#[test]
fn a_whole_command_must_be_the_recorded_one() {
    for name in ["50-permission-exact", "120-permission-exact"] {
        let d = dialog(name);
        assert_eq!(d.hidden, None);
        let call = Call {
            step: 4,
            command: EXACT.into(),
        };
        let asked = ask(&d, Some(&call));
        assert_eq!(asked.refused, None, "{name}");
        assert_eq!(asked.answers, [(Answer::Once, 1), (Answer::Cancel, 4)]);
        let other = Call {
            step: 4,
            command: EXACT.replace("second", "third"),
        };
        assert_eq!(ask(&d, Some(&other)).refused, Some(MISMATCHED), "{name}");
    }
    let compound = dialog("50-permission-compound");
    let call = Call {
        step: 1,
        command: "command -v clank; clank send --to discussion -m \"hi\"".into(),
    };
    let asked = ask(&compound, Some(&call));
    assert_eq!(asked.answers, [(Answer::Once, 1), (Answer::Cancel, 2)]);
    assert!(asked.local.is_empty());
}

/// The dialog agy 1.5.30 drew in Auto mode (the user's report): a reason
/// above it, its command folded with `…`, and its grants cut to the pane's
/// width. The grants stay as drawn, cut, and are never offered remotely;
/// once and cancel are answerable only with a record that matches.
#[test]
fn a_1_5_30_dialog_keeps_its_cut_grants_local() {
    let screen = "Reason: The command sends a message to `discussion`, …\n\
         Requesting permission for:\n   clank send --to discussion -m \"Honest post-mortem\n   \
         … (2 lines hidden)\nRun this command?\n\u{1b}[94m> 1. Yes, run command\u{1b}[0m\n  \
         2. Yes, and always allow in this conversation for …\n  \
         3. Yes, and always allow for commands that start wi…\n  4. No, cancel\n  \
         ↑/↓ Navigate · tab Amend · ctrl+g edit/expand comma…\n";
    let d = match seen(screen) {
        Seen::Permission(d) => d,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        d.reason.as_deref(),
        Some("Reason: The command sends a message to `discussion`, …")
    );
    assert_eq!(d.hidden, Some(2));
    let call = Call {
        step: 9,
        command: "clank send --to discussion -m \"Honest post-mortem\nsecond\nthird\"".into(),
    };
    let asked = ask(&d, Some(&call));
    assert_eq!(asked.answers, [(Answer::Once, 1), (Answer::Cancel, 4)]);
    assert_eq!(
        asked.local,
        [
            "Yes, and always allow in this conversation for …",
            "Yes, and always allow for commands that start wi…"
        ]
    );
    assert_eq!(ask(&d, None).refused, Some(UNRECORDED));
}

/// Options clank has not seen (no `No, cancel` last, or numbering with a
/// gap) are not read as the permission dialog's answers.
#[test]
fn unknown_options_are_not_answered() {
    let screen = captured("50-permission-compound");
    let call = Call {
        step: 1,
        command: "command -v clank; clank send --to discussion -m \"hi\"".into(),
    };
    let renamed = screen.replace("No, cancel", "No, and tell agy why");
    match seen(&renamed) {
        Seen::Permission(d) => assert_eq!(ask(&d, Some(&call)).refused, Some(UNKNOWN_OPTIONS)),
        other => panic!("{other:?}"),
    }
    let gapped = screen.replace("2. No, cancel", "3. No, cancel");
    assert!(matches!(seen(&gapped), Seen::Unrecognised(_)), "{gapped}");
}

/// The record while the dialog was open names the call by its step and
/// holds its command whole; once answered, the next step says how.
#[test]
fn the_record_names_the_call_and_its_outcome() {
    let pending = recorded("transcript_permission_pending");
    let call = pending_call(&pending).expect("the call");
    assert_eq!(call.step, 4);
    assert_eq!(call.command, EXACT);
    assert_eq!(settled(Some(&pending), &call), Observed::Pending);
    let after = recorded("transcript_permission_settled");
    assert_eq!(
        settled(Some(&after), &call),
        Observed::Outcome(Settled::Ran)
    );
    assert_eq!(pending_call(&after), None);
    let refused = Call {
        step: 1,
        command: "clank send --to discussion -m \"hot reload check\"".into(),
    };
    assert_eq!(
        settled(Some(&after), &refused),
        Observed::Outcome(Settled::Denied)
    );
    let replaced = Call {
        step: 4,
        command: "clank send --to discussion -m \"other\"".into(),
    };
    assert_eq!(
        settled(Some(&after), &replaced),
        Observed::Outcome(Settled::Otherwise)
    );
    assert!(Answer::Once.led_to(Settled::Ran));
    assert!(Answer::Cancel.led_to(Settled::Denied));
    assert!(!Answer::Once.led_to(Settled::Denied));
    assert!(!Answer::Cancel.led_to(Settled::Ran));
}

/// A newest step that is not one run_command call is no pending call.
#[test]
fn only_a_single_run_command_call_is_pending() {
    let record = recorded("transcript_permission_pending");
    let mut lines: Vec<serde_json::Value> = record
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let last = lines.last_mut().unwrap();
    let call = last["tool_calls"][0].clone();
    let mut two = last.clone();
    two["tool_calls"] = serde_json::json!([call.clone(), call.clone()]);
    let mut other = last.clone();
    other["tool_calls"][0]["name"] = "view_file".into();
    let mut generic = last.clone();
    generic["type"] = "GENERIC".into();
    for changed in [two, other, generic] {
        *lines.last_mut().unwrap() = changed;
        let text = lines
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(pending_call(&text), None);
    }
}

#[test]
fn a_digit_is_its_key_s_byte() {
    assert_eq!(key(1), "49");
    assert_eq!(key(4), "52");
}

/// A dialog that folds nothing must show the record's command exactly: a
/// record that goes on past what is drawn is another command.
#[test]
fn an_unfolded_dialog_matches_no_longer_record() {
    let d = dialog("120-permission-exact");
    let longer = Call {
        step: 4,
        command: format!("{EXACT}; rm -rf scratch"),
    };
    assert_eq!(ask(&d, Some(&longer)).refused, Some(MISMATCHED));
}

/// `Yes, run command` must be the first option for once to be given, as
/// `No, cancel` must be the last for cancel.
#[test]
fn once_must_be_the_first_option() {
    let screen =
        captured("50-permission-compound").replace("Yes, run command", "Yes, run it twice");
    let call = Call {
        step: 1,
        command: "command -v clank; clank send --to discussion -m \"hi\"".into(),
    };
    match seen(&screen) {
        Seen::Permission(d) => assert_eq!(ask(&d, Some(&call)).refused, Some(UNKNOWN_OPTIONS)),
        other => panic!("{other:?}"),
    }
}

/// A call that failed for another reason was neither run nor refused.
#[test]
fn an_error_that_is_no_refusal_is_otherwise() {
    let record = recorded("transcript_permission_settled")
        .replace("user denied permission", "sandbox unavailable");
    let refused = Call {
        step: 1,
        command: "clank send --to discussion -m \"hot reload check\"".into(),
    };
    assert_eq!(
        settled(Some(&record), &refused),
        Observed::Outcome(Settled::Otherwise)
    );
}

/// A record that could not be read, is empty, or was cut before the
/// call's step says nothing of the call; one cut after it, mid-line, says
/// it is still pending.
#[test]
fn a_record_that_does_not_hold_the_call_is_no_evidence() {
    let pending = recorded("transcript_permission_pending");
    let call = pending_call(&pending).unwrap();
    assert_eq!(settled(None, &call), Observed::Unobservable);
    assert_eq!(settled(Some(""), &call), Observed::Unobservable);
    let lines: Vec<&str> = pending.lines().collect();
    let last = lines.last().unwrap();
    let cut = format!(
        "{}\n{}",
        lines[..lines.len() - 1].join("\n"),
        &last[..last.len() / 2]
    );
    assert_eq!(settled(Some(&cut), &call), Observed::Unobservable);
    let settled_text = recorded("transcript_permission_settled");
    let next = settled_text
        .lines()
        .find(|l| l.contains("\"step_index\":5"))
        .unwrap();
    let half = format!("{pending}\n{}", &next[..next.len() / 2]);
    assert_eq!(settled(Some(&half), &call), Observed::Pending);
}
