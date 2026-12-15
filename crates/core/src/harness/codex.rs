//! Codex. Its Stop hook is synchronous: it holds the turn, and a
//! `{"decision":"block","reason":…}` on stdout continues the agent with the
//! reason as its next prompt.

use super::models::{Carrier, Evidence, Models, Record, Setting, Spelling, text};
use super::{Adapter, Answer, Behaviour, Deadline, Protocol, Stop, Stream};
use crate::hook_io::{CodexBlockDecision, HOOK_OK_EXIT, HookOutcome};
use crate::vocab::Tool;

pub static ADAPTER: Adapter = Adapter {
    tool: Tool::Codex,
    name: "Codex",
    protocol: Protocol::Common,
    session_env: "CODEX_THREAD_ID",
    start_sends_transcript: false,
    behaviour: Behaviour {
        stop: Stop::Blocking,
        deadline: Deadline::HarnessEnds,
        lists_background_tasks: false,
        reports_background_completion: false,
        session_start_reaches_model: false,
    },
    models: Models {
        model: Some(Setting {
            carrier: Carrier::Flag("--model"),
            spellings: &[
                Spelling::Flag("--model"),
                Spelling::Flag("-m"),
                Spelling::Config {
                    flags: CONFIG,
                    key: "model",
                },
            ],
            values: &[],
        }),
        // 0.177 has no effort flag: only the config key sets it.
        effort: Some(Setting {
            carrier: Carrier::Config {
                flag: "-c",
                key: "model_reasoning_effort",
            },
            spellings: &[Spelling::Config {
                flags: CONFIG,
                key: "model_reasoning_effort",
            }],
            values: &[],
        }),
        record: Some(Record {
            claim: "rollout turn_context payload.model",
            read: recorded_model,
        }),
    },
    recorded: include_str!("../../tests/fixtures/codex/manifest.json"),
    answer,
    classify: None,
};

const CONFIG: &[&str] = &["-c", "--config"];

/// The model and effort a rollout's `turn_context` line says its turn ran
/// with. The rollout is the session's own file, so the line names no
/// session.
fn recorded_model(line: &str) -> Option<Evidence> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if text(&v, "type")? != "turn_context" {
        return None;
    }
    let payload = v.get("payload")?;
    Some(Evidence {
        model: text(payload, "model")?.to_string(),
        effort: text(payload, "effort").map(str::to_string),
        at: text(&v, "timestamp").map(str::to_string),
        session: None,
    })
}

fn answer(outcome: &HookOutcome) -> Answer {
    match outcome {
        HookOutcome::Continue { reason } => Answer::said(
            Stream::Stdout,
            serde_json::json!(CodexBlockDecision::from_reason(reason)).to_string(),
            HOOK_OK_EXIT,
            true,
        ),
        _ => Answer::unrenewable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::fixtures::recorded;
    use crate::harness::{parse_session_start, parse_stop};
    use crate::turn_policy::TaskSnapshot;

    /// The recorded Stop parses with its turn, and, sending no listing,
    /// is no snapshot rather than an empty one.
    #[test]
    fn the_recorded_stop_names_its_turn_and_lists_nothing() {
        let input = parse_stop(&recorded("codex", "stop_hello.json")).unwrap();
        assert_eq!(
            input.session_id.as_str(),
            "019e5385-ed97-7603-8561-dd9024328ff9"
        );
        assert_eq!(
            input.turn_id.as_deref(),
            Some("019e5386-1684-7250-a7fc-1823f4b8c1be")
        );
        assert!(!input.stop_hook_active);
        assert_eq!(TaskSnapshot::of(&input), TaskSnapshot::Unavailable);
    }

    /// Synthetic: no Codex SessionStart has been recorded. The shape is the
    /// one Codex 0.153's embedded schema declares, with no transcript.
    #[test]
    fn a_session_start_parses_without_a_transcript() {
        let start = parse_session_start(
            r#"{"session_id":"019e5385-ed97-7603-8561-dd9024328ff9","cwd":"/r",
                "hook_event_name":"SessionStart","source":"startup"}"#,
        )
        .unwrap();
        assert_eq!(start.source.as_deref(), Some("startup"));
        assert_eq!(start.transcript_path, None);
    }

    #[test]
    fn a_continuation_is_a_block_decision_on_stdout() {
        assert_eq!(
            ADAPTER.answer(&HookOutcome::Continue {
                reason: "line 1\n\"quoted\"".into()
            }),
            Answer::said(
                Stream::Stdout,
                r#"{"decision":"block","reason":"line 1\n\"quoted\""}"#,
                HOOK_OK_EXIT,
                true
            )
        );
        assert_eq!(
            ADAPTER.answer(&HookOutcome::RenewWait),
            Answer::unrenewable()
        );
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    /// Synthetic, in the shape codex-cli 0.177.3 writes a rollout.
    #[test]
    fn a_turn_context_names_its_model_and_effort() {
        let line = r#"{"timestamp":"2026-12-15T12:42:06.505Z","type":"turn_context","payload":{"model":"gpt-6-astra","effort":"xhigh","cwd":"/r"}}"#;
        assert_eq!(
            recorded_model(line),
            Some(Evidence {
                model: "gpt-6-astra".into(),
                effort: Some("xhigh".into()),
                at: Some("2026-12-15T12:42:06.505Z".into()),
                session: None,
            })
        );
        assert_eq!(
            recorded_model(r#"{"type":"session_meta","payload":{"model":"x"}}"#),
            None
        );
    }

    #[test]
    fn a_pin_rides_in_the_model_flag_and_the_effort_config_key() {
        let args = ADAPTER
            .pin_args(
                super::super::models::Pin {
                    model: Some("gpt-6.3-astra"),
                    effort: Some("xhigh"),
                },
                &[],
            )
            .unwrap();
        assert_eq!(
            args,
            [
                "--model",
                "gpt-6.3-astra",
                "-c",
                "model_reasoning_effort=\"xhigh\""
            ]
        );
    }
    #[test]
    fn a_short_config_flag_with_an_equals_sign_is_a_raw_choice() {
        let pin = |model, effort| super::super::models::Pin { model, effort };
        for (pinned, raw) in [
            (pin(Some("m"), None), "-c=model=\"other\""),
            (pin(None, Some("high")), "-c=model_reasoning_effort=\"low\""),
        ] {
            assert!(
                matches!(
                    ADAPTER.pin_args(pinned, &[raw.to_string()]),
                    Err(super::super::models::Refusal::Raw { .. })
                ),
                "{raw}"
            );
        }
    }
}
