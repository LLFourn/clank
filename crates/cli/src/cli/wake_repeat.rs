//! What a repeated delivery says, and where a Stop sits in the agent's own
//! record, which is what repeat counting places it by.
//!
//! The count itself is the monitor's ([`clank_core::turn_policy`]):
//! repeated delivery is a fact about delivery, not proof the agent did
//! nothing, so it escalates only the wording of the message and grants no
//! authority over the user's instructions.
//!
//! What each adapter can tell clank:
//! - **Claude** records each turn, and its origin, in its transcript. A
//!   Stop is placed by its newest turn record, so a repeated or replayed
//!   invocation is not counted again, and a person's own turn resets the
//!   count.
//! - **Codex** records its turn events in its rollout but not their origin.
//!   A Stop is placed by its newest turn event, so repeats are not counted
//!   again, and nothing resets on a turn.
//!
//! Placement assumes an append-only record: a record that is replaced or
//! compacted can make a new Stop look old until the items change.
//! - **OpenCode** names neither: each continuation counts, and nothing
//!   resets on a turn.
//! - **Grok** hands work over through its own wait, not this hook's
//!   continuation, and is not counted.

use std::path::Path;

use clank_core::turn_policy::ESCALATE_AT;

/// The paragraph the hook adds once the same items have been delivered
/// [`ESCALATE_AT`] times: the repetition, the limits it does not lift,
/// and `duties`, one line per item saying what discharges it.
pub(crate) fn escalation(count: u32, duties: &[String]) -> Option<String> {
    (count >= ESCALATE_AT).then(|| {
        let mut text = format!(
            "\n\nRepeated {count} times unchanged; still owed. Repetition grants no new authority: \
             follow the user's latest instruction, any explicit pause, and the reason given for \
             any rejected action.\nBackground work: `clank attend <name>` (subagent), \
             `clank run` (shell)."
        );
        if !duties.is_empty() {
            for duty in duties {
                text.push('\n');
                text.push_str(duty);
            }
        }
        text
    })
}

/// Where a Stop comes from in the agent's own record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Boundary {
    pub(crate) turn: String,
    /// The offset of the record that placed it.
    pub(crate) position: u64,
    /// The harness recorded the turn as a person's.
    pub(crate) human: bool,
}

/// How far back a record is read for its newest boundary: a boundary
/// further back is unknown, never guessed.
const WINDOW: u64 = 256 * 1024;

/// A Claude transcript's newest turn, placed at its own prompt record: its
/// `promptId`, and whether Claude recorded it as a person's (`origin.kind`
/// of `human`). A tool result shares its turn's `promptId` and is never a
/// turn's start, so a turn whose prompt lies further back than the window
/// is unknown, not placed at a later fragment of it.
pub(crate) fn claude_boundary(transcript: &Path) -> Option<Boundary> {
    let (newest, started) = claude_scan(transcript)?;
    started.filter(|b| newest.as_deref() == Some(b.turn.as_str()))
}

/// The newest turn a Claude transcript names in its last [`WINDOW`], by
/// any of that turn's records, and the newest prompt record in view.
fn claude_scan(transcript: &Path) -> Option<(Option<String>, Option<Boundary>)> {
    let (_, lines) = crate::cli::web::transcript::Tail::open(transcript, WINDOW).ok()?;
    let mut newest: Option<String> = None;
    let mut started: Option<Boundary> = None;
    for line in &lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line.text) else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) != Some("user")
            || super::recovery::claude_compact_summary(&v)
        {
            continue;
        }
        let Some(id) = v.get("promptId").and_then(|p| p.as_str()) else {
            continue;
        };
        if newest.as_deref() != Some(id) {
            newest = Some(id.to_string());
        }
        let prompt = !v
            .pointer("/message/content")
            .and_then(|c| c.as_array())
            .is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
            });
        if prompt && started.as_ref().is_none_or(|b| b.turn != id) {
            started = Some(Boundary {
                turn: id.to_string(),
                position: line.offset,
                human: v.pointer("/origin/kind").and_then(|k| k.as_str()) == Some("human"),
            });
        }
    }
    Some((newest, started))
}

/// Where a Stop of `tool`'s sits in `record`, as far as the adapter can
/// say: the turn's boundary; else the turn alone, which a Claude
/// transcript still names by the turn's later records once its prompt is
/// further back than the window, Codex's hook is told (`turn_id`), and
/// agy's transcript names by its latest start; else nothing. With it,
/// how much of the record there was to read, measured before the
/// reading: anything written during it leaves the record longer than the
/// place vouches for, never shorter.
pub(crate) fn place(
    tool: clank_core::Tool,
    record: Option<&Path>,
    turn_id: Option<&str>,
) -> clank_core::turn_policy::TurnPlace {
    use clank_core::Tool;
    let read_to = record
        .filter(|_| matches!(tool, Tool::Claude | Tool::Codex | Tool::Agy))
        .and_then(|record| crate::cli::web::transcript::Tail::open(record, 0).ok())
        .map(|(tail, _)| tail.at())
        .map(|(file, len)| clank_core::turn_policy::ReadTo { file, len });
    let boundary = match (tool, record, turn_id) {
        (Tool::Claude, Some(record), _) => claude_boundary(record),
        (Tool::Codex, Some(record), Some(turn)) => codex_boundary(record, turn),
        _ => None,
    };
    if let Some(b) = boundary {
        return clank_core::turn_policy::TurnPlace {
            turn: Some(b.turn),
            position: Some(b.position),
            human_turn: b.human,
            read_to,
        };
    }
    clank_core::turn_policy::TurnPlace {
        turn: match (tool, record) {
            (Tool::Claude, Some(record)) => claude_scan(record).and_then(|(newest, _)| newest),
            (Tool::Codex, _) => turn_id.map(str::to_string),
            (Tool::Agy, Some(record)) => crate::cli::recovery::latest_turn(record, Tool::Agy),
            _ => None,
        },
        position: None,
        human_turn: false,
        read_to,
    }
}

/// The newest record Codex turn `turn` names in its rollout's last
/// [`WINDOW`], which a Stop of that turn follows: its start, end or abort,
/// or a completed `UserMessage` or `AgentMessage` item (cli 0.149.0 to
/// 0.179.0). Records of other turns, tool, reasoning and token records do
/// not move it. A turn naming nothing in the window is unknown.
pub(crate) fn codex_boundary(rollout: &Path, turn: &str) -> Option<Boundary> {
    let (_, lines) = crate::cli::web::transcript::Tail::open(rollout, WINDOW).ok()?;
    let mut newest = None;
    for line in &lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line.text) else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) != Some("event_msg")
            || v.pointer("/payload/turn_id").and_then(|id| id.as_str()) != Some(turn)
        {
            continue;
        }
        let places = match v.pointer("/payload/type").and_then(|k| k.as_str()) {
            Some("task_started" | "task_complete" | "turn_aborted") => true,
            // A `HookPrompt` is left out: Codex writes it once the Stop's
            // hook has answered, so it would move a Stop already counted
            // and count a re-read of that same Stop again.
            Some("item_completed") => matches!(
                v.pointer("/payload/item/type").and_then(|k| k.as_str()),
                Some("UserMessage" | "AgentMessage")
            ),
            _ => false,
        };
        if places {
            newest = Some(line.offset);
        }
    }
    newest.map(|position| Boundary {
        turn: turn.to_string(),
        position,
        // clank's own typed prompts are `UserMessage`s too, so the
        // rollout never says a person began the turn.
        human: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wording_escalates_at_the_threshold_with_its_limits_and_duties() {
        let duties = vec!["- message m1: handle it".to_string()];
        assert_eq!(escalation(ESCALATE_AT - 1, &duties), None);
        let text = escalation(ESCALATE_AT, &duties).unwrap();
        assert!(text.contains(&format!("{ESCALATE_AT} times unchanged")));
        for kept in [
            "user's latest instruction",
            "explicit pause",
            "reason given for any rejected action",
            "grants no new authority",
        ] {
            assert!(text.contains(kept), "{kept}");
        }
        assert!(text.ends_with("\n- message m1: handle it"));
        assert!(
            !text.contains("clank block"),
            "a block is the duty's to offer"
        );
        assert!(text.contains("`clank attend <name>`"), "{text}");
        assert!(text.contains("`clank run`"), "{text}");
    }

    /// A person's typed prompt is human; a hook wake, a peer's message,
    /// clank's own recovery wake, a tool result and anything unmarked are
    /// not. The boundary is where the newest turn begins.
    #[test]
    fn a_claude_turn_is_a_persons_only_when_claude_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let user = |id: &str, origin: Option<&str>, text: &str| {
            let mut v = serde_json::json!({"type":"user","promptId":id,"message":{"content":text}});
            if let Some(kind) = origin {
                v["origin"] = serde_json::json!({ "kind": kind });
            }
            v.to_string()
        };
        let latest = |lines: &[String]| {
            std::fs::write(&path, lines.join("\n") + "\n").unwrap();
            claude_boundary(&path).map(|b| (b.turn, b.human, b.position))
        };
        assert_eq!(
            latest(&[user("p1", Some("human"), "please stop")]),
            Some(("p1".into(), true, 0))
        );
        for (origin, text) in [
            (
                Some("task-notification"),
                "Clank wait returned work for `claude`",
            ),
            (Some("peer"), "Another Claude session sent a message"),
            (
                None,
                &*crate::cli::recovery::wake_text("clank-recovery-t1-1"),
            ),
            (None, "[Request interrupted by user]"),
        ] {
            let first = user("p1", Some("human"), "earlier");
            let at = first.len() as u64 + 1;
            assert_eq!(
                latest(&[first, user("p2", origin, text)]),
                Some(("p2".into(), false, at)),
                "{origin:?} {text}"
            );
        }
        let tool_result =
            r#"{"type":"user","promptId":"p1","message":{"content":[{"type":"tool_result"}]}}"#;
        assert_eq!(
            latest(&[user("p1", Some("human"), "go"), tool_result.into()]),
            Some(("p1".into(), true, 0)),
            "a tool result belongs to its turn, and does not move it"
        );
        assert_eq!(latest(&[]), None);
    }

    fn codex_rollout(name: &str) -> Vec<String> {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
    }

    const CAPTURED: &str = "codex_screens/0.179.0/rollout-prompts.jsonl";
    const INTERLEAVED: &str = "codex_rollouts/0.149.0-interleaved-turns.jsonl";
    const CONTINUED: &str = "codex_rollouts/0.179.0-hook-continued-turn.jsonl";

    /// A rollout written as `lines`, read back by line index.
    struct Rollout {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        offsets: Vec<u64>,
    }

    impl Rollout {
        fn new(lines: &[String]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("rollout.jsonl");
            let mut r = Rollout {
                _dir: dir,
                path,
                offsets: Vec::new(),
            };
            std::fs::write(&r.path, "").unwrap();
            r.append(lines);
            r
        }

        fn append(&mut self, lines: &[String]) {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .unwrap();
            for line in lines {
                self.offsets.push(f.metadata().unwrap().len());
                writeln!(f, "{line}").unwrap();
            }
        }

        fn placed(&self, turn: &str) -> Option<usize> {
            let b = codex_boundary(&self.path, turn)?;
            assert!(!b.human, "a rollout never says a person began a turn");
            Some(self.offsets.iter().position(|&o| o == b.position).unwrap())
        }

        fn place(&self, turn: &str) -> clank_core::turn_policy::TurnPlace {
            place(clank_core::Tool::Codex, Some(&self.path), Some(turn))
        }
    }

    fn turn_of(line: &str) -> String {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        v.pointer("/payload/turn_id")
            .unwrap()
            .as_str()
            .unwrap()
            .into()
    }

    /// Codex 0.179.0's captured rollout of seven typed prompts, read after
    /// each line: the newest turn is placed at its latest `event_msg`
    /// line, its `UserMessage` and `AgentMessage` items as well as its
    /// start, end and abort, and never at a `response_item` repeating the
    /// prompt's words.
    #[test]
    fn a_codex_turn_is_placed_at_its_own_prompt_reply_and_turn_events() {
        let lines = codex_rollout(CAPTURED);
        let response_items = [1, 6, 10, 14, 18, 22, 26];
        let mut rollout = Rollout::new(&[]);
        let mut turn = String::new();
        let mut want = None;
        for (i, line) in lines.iter().enumerate() {
            rollout.append(std::slice::from_ref(line));
            if line.contains(r#""type":"task_started""#) {
                turn = turn_of(line);
            }
            if !response_items.contains(&i) {
                want = Some(i);
            }
            assert_eq!(rollout.placed(&turn), want, "after line {i}");
        }
    }

    /// Codex 0.149.0 recorded an aborted turn's command finishing after
    /// the next turn had begun. Read after each line, the new turn moves
    /// with its own start, prompt and reply only; its reasoning, command
    /// and token records, and the old turn's late command, move neither
    /// turn.
    #[test]
    fn a_codex_turn_is_not_moved_by_tool_or_token_records_or_another_turns() {
        let lines = codex_rollout(INTERLEAVED);
        let (old, new) = (turn_of(&lines[0]), turn_of(&lines[1]));
        let mut rollout = Rollout::new(&[]);
        let want_new = [
            None,
            Some(1),
            Some(1),
            Some(3),
            Some(3),
            Some(5),
            Some(5),
            Some(5),
            Some(5),
            Some(5),
        ];
        for (i, line) in lines.iter().enumerate() {
            rollout.append(std::slice::from_ref(line));
            assert_eq!(rollout.placed(&old), Some(0), "old, after line {i}");
            assert_eq!(rollout.placed(&new), want_new[i], "new, after line {i}");
        }
        assert_eq!(rollout.placed("never"), None);
    }

    /// One Codex 0.179.0 turn its Stop hook continued: a Stop is counted
    /// once however often the unchanged record is read, the hook's own
    /// `HookPrompt` does not count it again, and the agent's next reply
    /// makes the next Stop count.
    #[test]
    fn a_codex_turn_continued_by_its_hook_counts_each_stop_once() {
        use clank_core::turn_policy::{RepeatDecision, count_delivery};
        let lines = codex_rollout(CONTINUED);
        let turn = turn_of(&lines[0]);
        let items = vec!["m1".to_string()];
        let mut rollout = Rollout::new(&lines[..5]);
        assert_eq!(rollout.placed(&turn), Some(3));
        let RepeatDecision::Counted(first) = count_delivery(None, &items, &rollout.place(&turn))
        else {
            panic!("the first Stop counts");
        };
        assert_eq!(first.count, 1);
        assert_eq!(
            count_delivery(Some(&first), &items, &rollout.place(&turn)),
            RepeatDecision::Duplicate(1),
            "the same Stop read again"
        );
        rollout.append(&lines[5..6]);
        assert_eq!(
            count_delivery(Some(&first), &items, &rollout.place(&turn)),
            RepeatDecision::Duplicate(1),
            "the hook's own prompt is not a new Stop"
        );
        rollout.append(&lines[6..]);
        assert_eq!(rollout.placed(&turn), Some(6));
        let RepeatDecision::Counted(second) =
            count_delivery(Some(&first), &items, &rollout.place(&turn))
        else {
            panic!("the Stop after the agent's reply counts");
        };
        assert_eq!(second.count, 2);
        assert_eq!(
            count_delivery(Some(&second), &items, &rollout.place(&turn)),
            RepeatDecision::Duplicate(2)
        );
    }

    /// In Codex 0.179.0's captured rollout, a Stop of the second turn,
    /// placed at that turn's typed prompt, counts on from the first
    /// turn's Stop rather than resetting it, and the first turn's Stop
    /// replayed afterwards is the one already counted.
    #[test]
    fn a_codex_prompt_moves_its_turn_without_resetting_the_count() {
        use clank_core::turn_policy::{RepeatDecision, count_delivery};
        let lines = codex_rollout(CAPTURED);
        let (first_turn, second_turn) = (turn_of(&lines[0]), turn_of(&lines[5]));
        let items = vec!["m1".to_string()];
        let mut rollout = Rollout::new(&lines[..4]);
        let RepeatDecision::Counted(first) =
            count_delivery(None, &items, &rollout.place(&first_turn))
        else {
            panic!("the first Stop counts");
        };
        rollout.append(&lines[4..8]);
        assert_eq!(rollout.placed(&second_turn), Some(7));
        let second_place = rollout.place(&second_turn);
        assert!(!second_place.human_turn);
        let RepeatDecision::Counted(second) = count_delivery(Some(&first), &items, &second_place)
        else {
            panic!("the second turn's Stop counts");
        };
        assert_eq!(second.count, 2);
        assert_eq!(
            count_delivery(Some(&second), &items, &rollout.place(&first_turn)),
            RepeatDecision::Duplicate(2)
        );
    }

    /// A Codex turn whose start is further back than the window is placed
    /// by its own items still in view, and is unknown while none are.
    #[test]
    fn a_codex_turn_is_placed_by_its_items_in_the_window_only() {
        let lines = codex_rollout(CONTINUED);
        let turn = turn_of(&lines[0]);
        let anchor = r#""aggregated_output":"redacted""#;
        assert!(lines[7].contains(anchor));
        let big = lines[7].replace(
            anchor,
            &format!(
                r#""aggregated_output":"{}""#,
                "x".repeat(WINDOW as usize + 1024)
            ),
        );
        let mut rollout = Rollout::new(&lines[..4]);
        rollout.append(&[big]);
        assert_eq!(rollout.placed(&turn), None);
        rollout.append(&lines[5..7]);
        assert_eq!(rollout.placed(&turn), Some(6));
    }

    /// A Claude turn whose own prompt is further back than the window is
    /// unknown, not placed at a later tool result of the same turn.
    #[test]
    fn a_claude_turn_is_placed_only_at_its_own_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let prompt = r#"{"type":"user","promptId":"p1","origin":{"kind":"human"},"message":{"content":"go"}}"#;
        let big = format!(
            r#"{{"type":"user","promptId":"p1","message":{{"content":[{{"type":"tool_result","content":"{}"}}]}}}}"#,
            "x".repeat(WINDOW as usize + 1024)
        );
        std::fs::write(&path, format!("{prompt}\n{big}\n")).unwrap();
        assert_eq!(claude_boundary(&path), None);
        std::fs::write(&path, format!("{prompt}\n")).unwrap();
        assert_eq!(claude_boundary(&path).map(|b| b.position), Some(0));
    }
}
