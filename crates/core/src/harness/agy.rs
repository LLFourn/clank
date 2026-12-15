//! Google Antigravity's CLI (`agy`). Its hooks are native: one `hooks.json`
//! entry per event, a camelCase payload naming the `conversationId` on
//! stdin, and JSON on stdout. Its Stop hook runs synchronously and holds
//! the agent loop until it answers, so clank never parks it: the Stop is a
//! handoff, answered at once, that asks the agent to run its own background
//! `clank wait` when none is registered. That wait's exit wakes the idle
//! model in a fresh execution. `{"decision":"continue","reason":…}`
//! re-enters the loop with the reason injected as a system message, at most
//! [`MAX_CONTINUATIONS`] times in one execution.
//!
//! What clank reads of a payload is only what [`Event`] names: the
//! conversation, its root, the cwd, its transcript, and on a Stop why the
//! loop ended and how many times Stop hooks already continued it.
//! `fullyIdle` is a boolean, not a listing of tasks, and is never read as
//! one.

use std::path::PathBuf;

use serde::Deserialize;

use super::models::{Carrier, Evidence, Models, Record, Setting, Spelling, text};
use super::{Adapter, Answer, Behaviour, Deadline, Protocol, SessionStart, Stop, Stream};
use crate::hook_io::{HOOK_OK_EXIT, HookInput, HookOutcome};
use crate::ids::SessionId;
use crate::vocab::Tool;

pub static ADAPTER: Adapter = Adapter {
    tool: Tool::Agy,
    name: "agy (Antigravity CLI)",
    protocol: Protocol::AgyNative,
    session_env: SESSION_ENV,
    start_sends_transcript: true,
    behaviour: Behaviour {
        stop: Stop::Handoff,
        deadline: Deadline::NeverParks,
        lists_background_tasks: false,
        reports_background_completion: true,
        session_start_reaches_model: true,
    },
    // agy parses flags with Go's `flag` package: one dash or two.
    models: Models {
        model: Some(Setting {
            carrier: Carrier::Flag("--model"),
            spellings: &[Spelling::Flag("--model"), Spelling::Flag("-model")],
            values: &[],
        }),
        effort: Some(Setting {
            carrier: Carrier::Flag("--effort"),
            spellings: &[Spelling::Flag("--effort"), Spelling::Flag("-effort")],
            values: &["none", "low", "medium", "high", "xhigh", "max"],
        }),
        record: Some(Record {
            claim: "transcript_full PLANNER_RESPONSE model",
            read: recorded_model,
        }),
    },
    recorded: include_str!("../../tests/fixtures/agy/manifest.json"),
    answer,
    classify: None,
};

/// The model a planner step of the conversation's transcript was answered
/// by. The transcript is the conversation's own, so the step names none.
fn recorded_model(line: &str) -> Option<Evidence> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if text(&v, "type")? != "PLANNER_RESPONSE" {
        return None;
    }
    Some(Evidence {
        model: text(&v, "model")?.to_string(),
        effort: None,
        at: text(&v, "created_at").map(str::to_string),
        session: None,
    })
}

/// Exported by agy 1.5.25 into every hook and every `run_command` shell of
/// a conversation, replacing an inherited value.
pub const SESSION_ENV: &str = "ANTIGRAVITY_CONVERSATION_ID";

/// The Stop reason of a turn the model ended by answering. Every other
/// reason (`USER_CANCELED`, `ERROR`, `MAX_INVOCATIONS`, …) is a loop the
/// person or the harness cut short.
const TURN_ENDED: &str = "NO_TOOL_CALL";

/// How many times agy 1.5.27 lets Stop hooks continue one execution
/// (observed, `docs/harness-support.toml`). The Stop after the last of them
/// still reads [`TURN_ENDED`], and agy drops a `continue` from it unseen: no
/// system message, no model call, no further Stop. A person's next message
/// starts the count again, and so does a background command's exit that
/// wakes the idle model (1.5.30).
pub const MAX_CONTINUATIONS: u64 = 10;

/// The request that arms agy's background wait. Only a command run outside
/// agy's terminal sandbox reaches the monitor's socket: inside it the
/// connect fails `Operation not permitted` (1.5.30).
pub const ARM_WAIT: &str = "Run `clank wait` as one background run_command \
     (BypassSandbox: true, WaitMsBeforeAsync: 500, no NotificationTimeoutSeconds), then finish \
     the turn. Its exit wakes you. Do not poll it or start a second wait.";

/// agy 1.5.30 cut a background command's output above about 9,800
/// characters to its head and tail in the wake (observed), so a wake stays
/// under this.
pub const WAKE_OUTPUT_LIMIT: usize = 9_000;

fn answer(outcome: &HookOutcome) -> Answer {
    match outcome {
        HookOutcome::Continue { reason } => {
            Answer::said(Stream::Stdout, decision(reason), HOOK_OK_EXIT, true)
        }
        _ => Answer::unrenewable(),
    }
}

/// A Stop held open with `reason`, which agy injects before the loop runs
/// again.
pub fn decision(reason: &str) -> String {
    serde_json::json!({
        "decision": "continue",
        "reason": reason,
    })
    .to_string()
}

/// A SessionStart's answer: `context` injected as a system message.
pub fn session_start_answer(context: &str) -> String {
    serde_json::json!({
        "injectSteps": [{"systemMessage": {"systemMessage": context}}],
    })
    .to_string()
}

/// One native hook event.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub hook_event_name: String,
    pub conversation_id: SessionId,
    /// The conversation a subagent's belongs to; the conversation itself
    /// for the agent's own events.
    #[serde(default)]
    pub root_conversation_id: Option<String>,
    pub cwd: PathBuf,
    /// The conversation's `transcript_full.jsonl`, one line per step.
    #[serde(default)]
    pub transcript_path: Option<String>,
    #[serde(default)]
    pub termination_reason: Option<String>,
    /// How many times a Stop hook has continued this turn already.
    #[serde(default)]
    pub execution_num: u64,
    #[serde(default)]
    pub continuation_active: bool,
}

/// What a native event means to clank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An event of a conversation other than its root's: a subagent's,
    /// which clank leaves alone.
    Subagent,
    SessionStart,
    /// The agent's own Stop of a turn the model ended.
    TurnEnd,
    /// A turn end Stop hooks have already continued
    /// [`MAX_CONTINUATIONS`] times: a continuation from it would never
    /// reach the model.
    Capped,
    Other,
}

impl Event {
    pub fn kind(&self) -> Kind {
        if self
            .root_conversation_id
            .as_deref()
            .is_some_and(|root| root != self.conversation_id.as_str())
        {
            return Kind::Subagent;
        }
        match self.hook_event_name.as_str() {
            "SessionStart" => Kind::SessionStart,
            "Stop" if self.termination_reason.as_deref() == Some(TURN_ENDED) => {
                match self.execution_num >= MAX_CONTINUATIONS {
                    true => Kind::Capped,
                    false => Kind::TurnEnd,
                }
            }
            _ => Kind::Other,
        }
    }

    /// Whether a Stop hook already continued this execution. agy 1.5.25
    /// left `continuationActive` false on every Stop after a continuation
    /// and counted them in `executionNum` instead, so either one says so.
    pub fn continued(&self) -> bool {
        self.continuation_active || self.execution_num > 0
    }

    /// The Stop as clank's common hook input. agy sends no task listing,
    /// so it is absent, never empty.
    pub fn stop_input(&self) -> HookInput {
        HookInput {
            session_id: self.conversation_id.clone(),
            cwd: self.cwd.to_string_lossy().into_owned(),
            transcript_path: self.transcript_path.clone(),
            stop_hook_active: self.continued(),
            last_assistant_message: None,
            turn_id: None,
            background_tasks: None,
            agent_id: None,
            continuation_capped: self.kind() == Kind::Capped,
        }
    }

    pub fn session_start(&self) -> SessionStart {
        SessionStart {
            session_id: self.conversation_id.as_str().to_string(),
            cwd: self.cwd.to_string_lossy().into_owned(),
            source: None,
            transcript_path: self.transcript_path.clone(),
        }
    }
}

pub fn parse(raw: &[u8]) -> Result<Event, String> {
    serde_json::from_slice(raw).map_err(|e| format!("hook: parsing agy hook JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::fixtures::recorded;
    use crate::turn_policy::TaskSnapshot;

    fn event(file: &str) -> Event {
        parse(recorded("agy", file).as_bytes()).unwrap()
    }

    #[test]
    fn a_recorded_session_start_names_its_conversation() {
        let start = event("session_start.json");
        assert_eq!(start.kind(), Kind::SessionStart);
        let start = start.session_start();
        assert_eq!(start.session_id, "795158a8-a08a-4892-8567-a20f154479c0");
        assert_eq!(start.cwd, "/scratch/agy-lab/ws");
        assert_eq!(
            start.transcript_path.as_deref(),
            Some(
                "/home/user/.gemini/antigravity-cli/brain/795158a8-a08a-4892-8567-a20f154479c0/\
                 .system_generated/logs/transcript_full.jsonl"
            )
        );
    }

    #[test]
    fn a_recorded_turn_end_is_a_stop_no_hook_has_continued() {
        let stop = event("stop_turn_end.json");
        assert_eq!(stop.kind(), Kind::TurnEnd);
        let input = stop.stop_input();
        assert_eq!(
            input.session_id.as_str(),
            "795158a8-a08a-4892-8567-a20f154479c0"
        );
        assert!(!input.stop_hook_active);
        assert!(!input.continuation_capped);
        assert_eq!(input.transcript_path, stop.transcript_path);
        assert!(input.transcript_path.is_some());
        assert_eq!(TaskSnapshot::of(&input), TaskSnapshot::Unavailable);
    }

    /// `fullyIdle: false` says background work runs, and names none of it:
    /// the Stop is still no listing.
    #[test]
    fn a_recorded_stop_with_work_running_lists_nothing() {
        let stop = event("stop_background_running.json");
        assert_eq!(stop.kind(), Kind::TurnEnd);
        assert_eq!(
            TaskSnapshot::of(&stop.stop_input()),
            TaskSnapshot::Unavailable
        );
    }

    /// Recorded after a Stop hook answered `continue`: agy left
    /// `continuationActive` false and counted the continuation.
    #[test]
    fn a_recorded_continued_stop_reads_as_continued() {
        let stop = event("stop_continued.json");
        assert!(!stop.continuation_active);
        assert_eq!(stop.execution_num, 1);
        assert!(stop.continued());
        assert!(stop.stop_input().stop_hook_active);
    }

    /// The Stop of a turn a background command's exit woke: a fresh
    /// execution, which no Stop hook has continued.
    #[test]
    fn a_recorded_stop_after_a_background_wake_is_no_continuation() {
        let stop = event("stop_after_background_wake.json");
        assert_eq!(stop.kind(), Kind::TurnEnd);
        assert_eq!(stop.execution_num, 0);
        assert!(!stop.continued());
    }

    /// The other hooks agy runs are nothing clank acts on.
    #[test]
    fn recorded_tool_and_invocation_events_are_other() {
        for file in ["pre_invocation.json", "post_tool_use.json"] {
            assert_eq!(event(file).kind(), Kind::Other, "{file}");
        }
    }

    /// agy ignored a continuation from the Stop after its tenth, so that
    /// Stop is no turn end clank may answer; the next message's Stop is.
    #[test]
    fn a_recorded_stop_at_the_continuation_cap_is_capped() {
        let capped = event("stop_continuation_capped.json");
        assert_eq!(capped.execution_num, MAX_CONTINUATIONS);
        assert_eq!(capped.kind(), Kind::Capped);
        assert!(capped.stop_input().continuation_capped);
        let mut below: serde_json::Value =
            serde_json::from_str(&recorded("agy", "stop_continuation_capped.json")).unwrap();
        below["executionNum"] = (MAX_CONTINUATIONS - 1).into();
        let below = parse(below.to_string().as_bytes()).unwrap();
        assert_eq!(below.kind(), Kind::TurnEnd);
        assert!(!below.stop_input().continuation_capped);
        let reset = event("stop_after_cap_user_message.json");
        assert_eq!(reset.execution_num, 0);
        assert_eq!(reset.kind(), Kind::TurnEnd);
    }

    /// Synthetic: no canceled Stop has been recorded. The reasons are the
    /// ones agy 1.5.25's embedded hook documentation lists.
    #[test]
    fn a_stop_the_model_did_not_end_is_no_turn_end() {
        let mut raw: serde_json::Value =
            serde_json::from_str(&recorded("agy", "stop_turn_end.json")).unwrap();
        for reason in ["USER_CANCELED", "ERROR", "MAX_INVOCATIONS"] {
            raw["terminationReason"] = reason.into();
            assert_eq!(
                parse(raw.to_string().as_bytes()).unwrap().kind(),
                Kind::Other,
                "{reason}"
            );
        }
    }

    /// Synthetic: no subagent's hook has been recorded. A conversation
    /// that is not its own root is not the agent's.
    #[test]
    fn an_event_of_another_root_is_a_subagent_s() {
        let mut raw: serde_json::Value =
            serde_json::from_str(&recorded("agy", "stop_turn_end.json")).unwrap();
        raw["rootConversationId"] = "11111111-1111-4111-8111-111111111111".into();
        assert_eq!(
            parse(raw.to_string().as_bytes()).unwrap().kind(),
            Kind::Subagent
        );
    }

    #[test]
    fn a_continuation_holds_the_stop_open_on_stdout() {
        assert_eq!(
            ADAPTER.answer(&HookOutcome::Continue {
                reason: "arm".into()
            }),
            Answer::said(
                Stream::Stdout,
                r#"{"decision":"continue","reason":"arm"}"#,
                HOOK_OK_EXIT,
                true
            )
        );
    }

    #[test]
    fn a_session_start_answer_injects_a_system_message() {
        let v: serde_json::Value = serde_json::from_str(&session_start_answer("work")).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"injectSteps": [{"systemMessage": {"systemMessage": "work"}}]})
        );
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    #[test]
    fn a_recorded_planner_step_names_its_model() {
        let transcript =
            crate::harness::fixtures::recorded("agy", "transcript_background_wake.jsonl");
        let last = transcript.lines().rev().find_map(recorded_model);
        assert_eq!(
            last,
            Some(Evidence {
                model: "gemini-4-neon-xhigh".into(),
                effort: None,
                at: Some("2026-12-13T05:20:22Z".into()),
                session: None,
            })
        );
    }

    #[test]
    fn an_effort_agy_does_not_list_is_refused() {
        let pin = |effort| super::super::models::Pin {
            model: None,
            effort: Some(effort),
        };
        assert_eq!(
            ADAPTER.pin_args(pin("none"), &[]).unwrap(),
            ["--effort", "none"]
        );
        assert!(ADAPTER.pin_args(pin("ultra"), &[]).is_err());
        assert!(
            ADAPTER
                .pin_args(pin("low"), &["-effort=high".to_string()])
                .is_err(),
            "a one-dash spelling chooses it too"
        );
    }
}
