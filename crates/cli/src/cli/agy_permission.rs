//! agy's command-permission dialog, as a question a person can answer away
//! from its pane.
//!
//! No source agy owns carries the open dialog (agy 1.6.1,
//! `agy_permission_prompt` in docs/harness-support.toml): no hook fires for
//! it, its log names only a step, its SQLite store is a private encoding
//! that another agy process rewrites, and ACP serves only the sessions its
//! own process runs. Two sources together do: the pane shows that the
//! dialog is open and what it offers, and the transcript holds the call it
//! asks about, by step, whole, from before the dialog is drawn until the
//! next step records the answer's outcome. A dialog is answerable only
//! where the two agree; what only the screen shows stays visible, refused.

/// The screen's text with its escapes removed, line by line.
fn plain(screen: &str) -> Vec<String> {
    screen
        .lines()
        .map(|line| {
            let mut out = String::new();
            let mut chars = line.chars().peekable();
            while let Some(c) = chars.next() {
                if c != '\u{1b}' {
                    out.push(c);
                    continue;
                }
                match chars.next() {
                    Some('[') => {
                        for c in chars.by_ref() {
                            if ('@'..='~').contains(&c) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        while let Some(c) = chars.next() {
                            if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                            {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            out.trim_end().to_string()
        })
        .collect()
}

/// One option the dialog offers: the digit that picks it, and its label as
/// drawn, rows a long label wrapped onto joined by newlines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Offered {
    pub(crate) digit: u8,
    pub(crate) label: String,
}

/// The permission dialog as the screen draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dialog {
    /// The `Reason:` agy's Auto mode gives for asking, when it draws one.
    pub(crate) reason: Option<String>,
    /// The command's rows as drawn: a row opening with three spaces starts
    /// a line of the command, any other continues the one above, wrapped.
    pub(crate) rows: Vec<String>,
    /// How many of the command's lines agy folded away, when it did.
    pub(crate) hidden: Option<usize>,
    pub(crate) options: Vec<Offered>,
}

/// What the screen shows in place of the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seen {
    /// The command-permission dialog, recognised whole.
    Permission(Dialog),
    /// A dialog of agy's choices that is not one clank knows how to read:
    /// its text, to be shown and never answered.
    Unrecognised(String),
    /// No dialog of choices.
    Nothing,
}

/// The footer agy draws under a list of choices, and nowhere else.
const CHOICES_FOOTER: &str = "↑/↓ Navigate";
const QUESTION: &str = "Run this command?";
const REQUESTING: &str = "Requesting permission for:";
const ONCE: &str = "Yes, run command";
const CANCEL: &str = "No, cancel";

/// Read the dialog of choices `screen` (a pane dump, its colours kept or
/// not) shows. agy 1.6.1 draws the command-permission dialog as
/// `Requesting permission for:`, the command, `Run this command?`, its
/// numbered options and the `↑/↓ Navigate` footer; agy 1.5.30, in Auto
/// mode, a `Reason:` above it.
pub(crate) fn seen(screen: &str) -> Seen {
    let lines = plain(screen);
    let Some(footer) = lines.iter().rposition(|l| l.contains(CHOICES_FOOTER)) else {
        return Seen::Nothing;
    };
    // agy draws the same footer under the person's own menus (the slash
    // menu, the model picker), which ask nothing; a dialog that asks puts
    // its question above its choices.
    let unrecognised = || {
        let top = lines[..footer]
            .iter()
            .rposition(|l| l.trim_start().starts_with("───"))
            .map_or(0, |i| i + 1);
        let block = &lines[top..footer];
        if block.iter().any(|l| l.trim_end().ends_with('?')) {
            Seen::Unrecognised(block.join("\n").trim().to_string())
        } else {
            Seen::Nothing
        }
    };
    let Some(question) = lines[..footer].iter().rposition(|l| l.trim() == QUESTION) else {
        return unrecognised();
    };
    let Some(requesting) = lines[..question]
        .iter()
        .rposition(|l| l.trim() == REQUESTING)
    else {
        return unrecognised();
    };
    let Some(options) = options(&lines[question + 1..footer]) else {
        return unrecognised();
    };
    let mut rows: Vec<String> = lines[requesting + 1..question].to_vec();
    while rows.last().is_some_and(|r| r.trim().is_empty()) {
        rows.pop();
    }
    let hidden = rows.last().and_then(|r| folded(r));
    if hidden.is_some() {
        rows.pop();
    }
    if rows.is_empty() {
        return unrecognised();
    }
    Seen::Permission(Dialog {
        reason: reason(&lines[..requesting]),
        rows,
        hidden,
        options,
    })
}

/// The options under the question, or `None` unless every row is an
/// option or continues one and they are numbered 1, 2, … from the top.
fn options(rows: &[String]) -> Option<Vec<Offered>> {
    let mut out: Vec<Offered> = Vec::new();
    for row in rows.iter().filter(|r| !r.trim().is_empty()) {
        let text = row.trim_start();
        let text = text.strip_prefix('>').map_or(text, str::trim_start);
        let numbered = text.split_once(". ").and_then(|(n, label)| {
            let digit: u8 = n.parse().ok()?;
            (usize::from(digit) == out.len() + 1).then(|| (digit, label.to_string()))
        });
        match (numbered, out.last_mut()) {
            (Some((digit, label)), _) => out.push(Offered { digit, label }),
            (None, Some(last)) => {
                last.label.push('\n');
                last.label.push_str(row.trim());
            }
            (None, None) => return None,
        }
    }
    (out.len() >= 2 && out.len() <= 9).then_some(out)
}

/// The count in agy's `⋯ (21 lines hidden)` (1.6.1) or `… (18 lines
/// hidden)` (1.5.30).
fn folded(row: &str) -> Option<usize> {
    let rest = row.trim().strip_prefix(['⋯', '…'])?.trim_start();
    rest.strip_prefix('(')?
        .strip_suffix(" lines hidden)")?
        .parse()
        .ok()
}

/// The `Reason:` drawn above the request, up to the rule or header above
/// it.
fn reason(above: &[String]) -> Option<String> {
    let start = above
        .iter()
        .rposition(|l| l.trim_start().starts_with("Reason:"))?;
    let ruled = above[start..]
        .iter()
        .any(|l| l.trim_start().starts_with("───"));
    (!ruled).then(|| {
        above[start..]
            .iter()
            .map(|l| l.trim())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

/// The turn an agy permission question is filed under in the agent's
/// asking state, which agy's record has no id for; the call's step tells
/// its questions apart.
pub(crate) const PROMPT: &str = "agy-permission";

/// A run_command call agy recorded and has not recorded the outcome of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Call {
    pub(crate) step: u64,
    pub(crate) command: String,
}

/// Each step's latest record in `record`, agy's `transcript_full.jsonl`
/// (`transcript_supersession`).
fn steps(record: &str) -> std::collections::BTreeMap<u64, serde_json::Value> {
    record
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| Some((v.get("step_index")?.as_u64()?, v)))
        .collect()
}

/// The call the conversation waits on: its newest step, when that is the
/// model's response making exactly one run_command call. agy writes the
/// response before it draws the dialog and writes nothing more until the
/// call ends, so this is also a call that was allowed and still runs.
pub(crate) fn pending_call(record: &str) -> Option<Call> {
    let (step, newest) = steps(record).into_iter().next_back()?;
    pending_in(step, &newest)
}

/// The call `record` holds at `step`: `Some(None)` when that step makes no
/// single run_command call, `None` when the record does not reach it.
pub(crate) fn call_at(record: &str, step: u64) -> Option<Option<Call>> {
    Some(pending_in(step, steps(record).get(&step)?))
}

fn pending_in(step: u64, record: &serde_json::Value) -> Option<Call> {
    if record.get("type")?.as_str()? != "PLANNER_RESPONSE" {
        return None;
    }
    let [call] = record.get("tool_calls")?.as_array()?.as_slice() else {
        return None;
    };
    if call.get("name")?.as_str()? != "run_command" {
        return None;
    }
    let command = call.get("args")?.get("CommandLine")?.as_str()?.to_string();
    Some(Call { step, command })
}

/// What agy recorded for a call once it was answered, at the step after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settled {
    /// The command ran: its step finished or runs on in the background,
    /// whatever its exit.
    Ran,
    /// Its permission was refused.
    Denied,
    /// Something else ended it.
    Otherwise,
}

/// What agy's record says of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Observed {
    /// The record holds the call and nothing after it.
    Pending,
    /// The record holds the call's outcome, or holds another call at its
    /// step.
    Outcome(Settled),
    /// The record does not hold the call's step: unread, empty, or cut
    /// mid-rewrite. Evidence of nothing.
    Unobservable,
}

/// What `record` (its text, `None` when it could not be read) says of
/// `call`.
pub(crate) fn settled(record: Option<&str>, call: &Call) -> Observed {
    let Some(record) = record else {
        return Observed::Unobservable;
    };
    let steps = steps(record);
    let Some(at) = steps.get(&call.step) else {
        return Observed::Unobservable;
    };
    if pending_in(call.step, at).as_ref() != Some(call) {
        return Observed::Outcome(Settled::Otherwise);
    }
    let Some(next) = steps.get(&(call.step + 1)) else {
        return Observed::Pending;
    };
    let status = next.get("status").and_then(|s| s.as_str());
    let generic = next.get("type").and_then(|t| t.as_str()) == Some("GENERIC");
    Observed::Outcome(match status {
        Some("DONE" | "RUNNING") if generic => Settled::Ran,
        Some("ERROR")
            if generic
                && next
                    .get("error")
                    .and_then(|e| e.as_str())
                    .is_some_and(|e| e.contains("user denied permission")) =>
        {
            Settled::Denied
        }
        _ => Settled::Otherwise,
    })
}

/// An answer a person away from the pane may give.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Answer {
    /// Run the command this once.
    Once,
    /// Refuse it.
    Cancel,
}

impl Answer {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Answer::Once => ONCE,
            Answer::Cancel => CANCEL,
        }
    }

    /// Whether `settled` is what this answer leads agy to record.
    pub(crate) fn led_to(self, settled: Settled) -> bool {
        matches!(
            (self, settled),
            (Answer::Once, Settled::Ran) | (Answer::Cancel, Settled::Denied)
        )
    }
}

/// The dialog as a question: what it asks about and which of its options
/// can be given remotely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ask {
    /// The call's step, when agy recorded the call the dialog shows.
    pub(crate) step: Option<u64>,
    /// The whole command from agy's record, or the rows drawn when the
    /// record does not establish it.
    pub(crate) command: String,
    pub(crate) reason: Option<String>,
    /// What can be answered remotely, with the digit that picks it. Empty
    /// whenever [`Ask::refused`] says why.
    pub(crate) answers: Vec<(Answer, u8)>,
    /// The options that grant more than this once, as drawn: answered only
    /// in the pane, whose wording may be cut short.
    pub(crate) local: Vec<String>,
    pub(crate) refused: Option<&'static str>,
}

impl Ask {
    /// The recorded call this question is about: its identity, which the
    /// dialog's drawing (wrapping, cut labels, the selection) never
    /// changes.
    pub(crate) fn call(&self) -> Option<Call> {
        self.step.map(|step| Call {
            step,
            command: self.command.clone(),
        })
    }

    pub(crate) fn digit(&self, answer: Answer) -> Option<u8> {
        self.answers
            .iter()
            .find(|(a, _)| *a == answer)
            .map(|(_, d)| *d)
    }
}

pub(crate) const UNRECORDED: &str = "agy has recorded no call for this dialog, so the command \
     shown may not be the whole of it. Answer in the terminal.";
pub(crate) const MISMATCHED: &str = "The dialog does not show the call agy recorded last, so \
     which command it asks about is not known. Answer in the terminal.";
pub(crate) const UNKNOWN_OPTIONS: &str = "agy offers options clank has not seen in this \
     dialog. Answer in the terminal.";

/// `dialog` as a question about `call`, the call agy recorded last.
pub(crate) fn ask(dialog: &Dialog, call: Option<&Call>) -> Ask {
    let local = dialog
        .options
        .iter()
        .filter(|o| o.label != ONCE && o.label != CANCEL)
        .map(|o| o.label.clone())
        .collect();
    let drawn = dialog.rows.join("\n");
    let mut out = Ask {
        step: None,
        command: drawn,
        reason: dialog.reason.clone(),
        answers: Vec::new(),
        local,
        refused: None,
    };
    let Some(call) = call else {
        out.refused = Some(UNRECORDED);
        return out;
    };
    if !shows(dialog, &call.command) {
        out.refused = Some(MISMATCHED);
        return out;
    }
    out.step = Some(call.step);
    out.command = call.command.clone();
    let first = dialog.options.first().filter(|o| o.label == ONCE);
    let last = dialog.options.last().filter(|o| o.label == CANCEL);
    match (first, last) {
        (Some(once), Some(cancel)) => {
            out.answers = vec![(Answer::Once, once.digit), (Answer::Cancel, cancel.digit)];
        }
        _ => out.refused = Some(UNKNOWN_OPTIONS),
    }
    out
}

/// Whether the rows `dialog` draws are `command`'s: all of it, or, when agy
/// folded lines away, its opening and exactly as many lines as it says are
/// hidden. Compared without whitespace, which wrapping moves.
fn shows(dialog: &Dialog, command: &str) -> bool {
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let drawn = squash(&dialog.rows.concat());
    let whole = squash(command);
    match dialog.hidden {
        None => drawn == whole,
        Some(hidden) => {
            let started = dialog.rows.iter().filter(|r| r.starts_with("   ")).count();
            whole.len() > drawn.len()
                && whole.starts_with(&drawn)
                && started + hidden == command.lines().count()
        }
    }
}

/// The bytes `zellij action write` sends for `digit`'s key.
pub(crate) fn key(digit: u8) -> String {
    (b'0' + digit).to_string()
}

#[cfg(test)]
#[path = "agy_permission_tests.rs"]
mod tests;
