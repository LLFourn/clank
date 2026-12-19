//! Recovering an agent whose turn ended on a provider error.
//!
//! The harnesses run no Stop hook after an API-error turn, and Stop is
//! what re-arms clank's waker, so such an agent keeps its pending work and
//! nothing will ever deliver it again. This module is the decision half of
//! the fix:
//!
//! - which failures are worth retrying;
//! - how each harness's own ordered record is read for turn starts and
//!   ends, since hook timing cannot order them;
//! - the one durable episode per agent that bounds and attributes retries.
//!
//! The monitor owns the side effects (`monitor/`). The full contract is
//! the research plan `research-agent-stalls-and-provider-capacity-recovery`.

use std::path::{Path, PathBuf};

use clank_core::Tool;

use crate::agent_store::state::{self as doc, Kept};

/// The waits before each retry, in seconds; empty means escalate at once.
///
/// Classes are matched as each harness spells them. A class nobody listed
/// is treated as `unknown`: one late retry, then a person.
pub(crate) fn retries(class: &str) -> &'static [u64] {
    match class {
        "overloaded" | "server_overloaded" | "server_error" | "rate_limit" => &[60, 300, 900],
        "max_output_tokens" => &[60],
        "usage_limit_exceeded"
        | "authentication_failed"
        | "unauthorized"
        | "billing_error"
        | "account_on_hold"
        | "oauth_org_not_allowed"
        | "cloud_credential_error"
        | "model_not_found"
        | "invalid_request"
        | "cyber_policy"
        | "misalignment_policy_violation" => &[],
        _ => &[300],
    }
}

/// One fact from a harness's ordered record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fact {
    /// A turn began. `id` is the harness's own identity for it: Codex's
    /// `turn_id`, Claude's `promptId`, Grok's `turn_number`, OpenCode's user
    /// message id, the `step_index` of the step agy began it with. `text`
    /// is the prompt, where the record keeps it.
    Started { id: String, text: Option<String> },
    /// A turn ended. `id` is `None` where the record does not say which
    /// turn, and then it is the latest one started.
    Ended {
        id: Option<String>,
        outcome: Outcome,
    },
    /// The harness is re-running the latest turn by itself.
    NativeRetry,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "outcome", content = "class", rename_all = "snake_case")]
pub(crate) enum Outcome {
    Running,
    Completed,
    Failed(String),
    Interrupted,
}

/// What one turn is, as far as the record has said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnRec {
    pub(crate) id: String,
    pub(crate) text: Option<String>,
    pub(crate) outcome: Outcome,
    /// The harness has started re-running it by itself.
    pub(crate) retrying: bool,
}

/// The recent turns of one session, in order: the current-turn state every
/// recovery decision is made from.
///
/// `turns` is the record's word and nothing else writes it. What a Stop
/// says of the latest turn is held beside it, and every reader goes
/// through [`Self::latest`], [`Self::find`] or [`Self::after`], which
/// answer with the two together.
///
/// Bounded: a decision needs the latest turn and the turns since an
/// attempt was claimed, never the whole history.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    turns: std::collections::VecDeque<TurnRec>,
    /// An end was read after the latest start, for a turn whose start was
    /// not read: the record was entered mid-turn, and the latest turn is
    /// not here.
    unanchored: bool,
    /// What a Stop said of the latest turn, and that turn as it reads on
    /// the Stop's word. It stands only while it is still about the turn
    /// the record has latest, and the record still leaves that turn
    /// running: a newer turn, an end, an interruption or a native retry
    /// is the record's own word and needs nothing undone.
    stop: Option<(Stop, TurnRec)>,
}

/// What says a turn the record leaves running is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Its Stop hook reported it, and the record has not moved past that
    /// report's place.
    Reported,
    /// Its Stop hook reported a turn's end that cannot be placed: the
    /// record is not what the hook saw, or the hook did not say what it
    /// saw, and nothing says whether the turn went on. The turn is left
    /// as the record has it and read as neither running nor over.
    Unplaced,
}

const SNAPSHOT_TURNS: usize = 64;

impl Snapshot {
    pub(crate) fn apply(&mut self, fact: Fact) {
        match fact {
            Fact::Started { id, text } => {
                if self.turns.back().is_some_and(|t| t.id == id) {
                    return;
                }
                if self.turns.len() == SNAPSHOT_TURNS {
                    self.turns.pop_front();
                }
                self.unanchored = false;
                self.turns.push_back(TurnRec {
                    id,
                    text,
                    outcome: Outcome::Running,
                    retrying: false,
                });
            }
            Fact::Ended { id, outcome } => {
                let turn = match &id {
                    Some(id) => self.turns.iter_mut().rev().find(|t| &t.id == id),
                    None => self.turns.back_mut(),
                };
                match turn {
                    Some(turn) => {
                        turn.outcome = outcome;
                        turn.retrying = false;
                    }
                    None => self.unanchored = true,
                }
            }
            Fact::NativeRetry => {
                if let Some(turn) = self.turns.back_mut() {
                    turn.retrying = true;
                }
            }
        }
    }

    /// The latest turn: as the record has it, or as over where a Stop
    /// that still stands says so.
    pub(crate) fn latest(&self) -> Option<&TurnRec> {
        match self.standing_stop() {
            Some((Stop::Reported, over)) => Some(over),
            _ => self.turns.back(),
        }
    }

    /// What a Stop says of the latest turn, while it stands.
    fn stop(&self) -> Option<Stop> {
        self.standing_stop().map(|(said, _)| *said)
    }

    fn standing_stop(&self) -> Option<&(Stop, TurnRec)> {
        let recorded = self.turns.back()?;
        self.stop.as_ref().filter(|(_, turn)| {
            turn.id == recorded.id && recorded.outcome == Outcome::Running && !recorded.retrying
        })
    }

    /// Hold what a Stop says of the latest turn, or that none says
    /// anything.
    fn set_stop(&mut self, said: Option<Stop>) {
        self.stop = said.zip(self.turns.back()).map(|(said, recorded)| {
            let outcome = match said {
                Stop::Reported => Outcome::Completed,
                Stop::Unplaced => recorded.outcome.clone(),
            };
            (
                said,
                TurnRec {
                    outcome,
                    ..recorded.clone()
                },
            )
        });
    }

    /// Whether [`Self::latest`] is the record's latest turn: not when the
    /// record was entered mid-turn.
    pub(crate) fn anchored(&self) -> bool {
        !self.unanchored
    }

    /// The turns' ids, oldest first.
    pub(crate) fn ids(&self) -> impl Iterator<Item = &str> {
        self.turns.iter().map(|t| t.id.as_str())
    }

    /// The turns that began after `id`. When `id` is not here, every turn
    /// here began after it: what is read is always a suffix of the record.
    fn after(&self, id: &str) -> Vec<&TurnRec> {
        let from = self
            .turns
            .iter()
            .position(|t| t.id == id)
            .map_or(0, |i| i + 1);
        let last = self.turns.len().saturating_sub(1);
        (from..self.turns.len())
            .filter_map(|i| match i == last {
                true => self.latest(),
                false => self.turns.get(i),
            })
            .collect()
    }

    fn find(&self, id: &str) -> Option<&TurnRec> {
        self.latest()
            .filter(|t| t.id == id)
            .or_else(|| self.turns.iter().rev().find(|t| t.id == id))
    }
}

/// Reads one session's record a line at a time, in order.
#[derive(Debug)]
pub(crate) struct RecordReader {
    tool: Tool,
    /// The bound session, for a record that interleaves several.
    session: String,
    current: Option<String>,
    /// The current turn has ended: Claude closes a failed turn with the
    /// same marker as a finished one, and the first end is the true one;
    /// agy starts a turn without a person only once the last has ended.
    ended: bool,
}

impl RecordReader {
    pub(crate) fn new(tool: Tool, session: &str) -> Self {
        Self {
            tool,
            session: session.to_string(),
            current: None,
            ended: false,
        }
    }

    pub(crate) fn read(&mut self, line: &str) -> Option<Fact> {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        let fact = match self.tool {
            Tool::Codex => codex(&v),
            Tool::Claude => claude(&v, self.current.as_deref()),
            Tool::Grok => grok(&v),
            Tool::OpenCode => observed(&v, &self.session),
            Tool::Agy => agy(&v, self.ended),
        }?;
        match &fact {
            Fact::Started { id, .. } => {
                self.current = Some(id.clone());
                self.ended = false;
            }
            Fact::Ended { id: None, .. } if self.ended && self.tool == Tool::Claude => {
                return None;
            }
            Fact::Ended { .. } => self.ended = true,
            Fact::NativeRetry => self.ended = false,
        }
        Some(fact)
    }
}

fn string(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key).and_then(|s| s.as_str()).map(str::to_string)
}

/// Codex's rollout. Only `event_msg` records, which Codex writes itself;
/// a `response_item` carrying the same words is something somebody said.
fn codex(v: &serde_json::Value) -> Option<Fact> {
    if v.get("type")?.as_str()? != "event_msg" {
        return None;
    }
    let p = v.get("payload")?;
    let id = string(p, "turn_id")?;
    match p.get("type")?.as_str()? {
        "task_started" => Some(Fact::Started { id, text: None }),
        "task_complete" => Some(Fact::Ended {
            id: Some(id),
            outcome: match p.get("error").filter(|e| !e.is_null()) {
                Some(e) => Outcome::Failed(
                    string(e, "codex_error_info").unwrap_or_else(|| "unknown".into()),
                ),
                None => Outcome::Completed,
            },
        }),
        "turn_aborted" => Some(Fact::Ended {
            id: Some(id),
            outcome: Outcome::Interrupted,
        }),
        _ => None,
    }
}

/// Claude's transcript. A new turn is a user record whose `promptId` has
/// changed; a tool result shares its turn's id. A failure, a person's
/// interrupt and the `turn_duration` written as any turn closes name no
/// turn.
fn claude(v: &serde_json::Value, current: Option<&str>) -> Option<Fact> {
    match v.get("type")?.as_str()? {
        "system" if string(v, "subtype").as_deref() == Some("turn_duration") => Some(Fact::Ended {
            id: None,
            outcome: Outcome::Completed,
        }),
        "user" if claude_compact_summary(v) => None,
        "user" => {
            let id = string(v, "promptId")?;
            if Some(id.as_str()) == current {
                let interrupted = v
                    .get("message")?
                    .get("content")?
                    .as_array()?
                    .iter()
                    .filter_map(|b| b.get("text")?.as_str())
                    .any(|t| t.starts_with("[Request interrupted by user"));
                return interrupted.then_some(Fact::Ended {
                    id: None,
                    outcome: Outcome::Interrupted,
                });
            }
            let text = match v.get("message")?.get("content")? {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Array(blocks) => Some(
                    blocks
                        .iter()
                        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            };
            Some(Fact::Started { id, text })
        }
        "assistant" if v.get("isApiErrorMessage").and_then(|b| b.as_bool()) == Some(true) => {
            Some(Fact::Ended {
                id: None,
                outcome: Outcome::Failed(string(v, "error").unwrap_or_else(|| "unknown".into())),
            })
        }
        _ => None,
    }
}

/// Claude's compaction summary: a `user` record under the promptId of the
/// turn it followed, idle or not, that nobody prompted.
pub(crate) fn claude_compact_summary(v: &serde_json::Value) -> bool {
    v.get("isCompactSummary").and_then(|b| b.as_bool()) == Some(true)
}

/// Grok's `events.jsonl`. Its `turn_ended` carries no class and no turn:
/// the class is `unknown` rather than borrowed from a hook report that may
/// belong to another turn.
fn grok(v: &serde_json::Value) -> Option<Fact> {
    match v.get("type")?.as_str()? {
        "turn_started" => Some(Fact::Started {
            id: v.get("turn_number")?.to_string(),
            text: None,
        }),
        "turn_ended" => Some(Fact::Ended {
            id: None,
            outcome: match v.get("outcome")?.as_str()? {
                "completed" => Outcome::Completed,
                "error" => Outcome::Failed("unknown".into()),
                _ => Outcome::Interrupted,
            },
        }),
        _ => None,
    }
}

/// What clank's OpenCode plugin reported through `clank stop-hook
/// --observe`, one per line in [`observed_path`]. Lines for any other
/// session are not this session's turns, and an end that names no turn is
/// nobody's: it is never attached to whichever turn came last.
fn observed(v: &serde_json::Value, session: &str) -> Option<Fact> {
    if v.get("session")?.as_str()? != session {
        return None;
    }
    let turn = v.get("turn")?.as_str()?;
    if turn == "retry" {
        return Some(Fact::NativeRetry);
    }
    let id = Some(string(v, "id")?);
    match turn {
        "started" => Some(Fact::Started {
            id: id?,
            text: None,
        }),
        "completed" => Some(Fact::Ended {
            id,
            outcome: Outcome::Completed,
        }),
        "failed" => Some(Fact::Ended {
            id,
            outcome: Outcome::Failed(string(v, "class").unwrap_or_else(|| "unknown".into())),
        }),
        "interrupted" => Some(Fact::Ended {
            id,
            outcome: Outcome::Interrupted,
        }),
        _ => None,
    }
}

/// agy's `transcript_full.jsonl`, one line per step, each written once it
/// is over. A person's message starts a turn, and so does a system message
/// once the last turn is over: a Stop hook's `continue` or a background
/// command's exit, each of which runs the model again. The model ends a
/// turn by answering with no tool call, and a step Esc cancelled is written
/// `CANCELED`. Esc while the model is generating writes nothing, so that
/// turn stays open (agy 1.5.29, `docs/harness-support.toml`).
fn agy(v: &serde_json::Value, ended: bool) -> Option<Fact> {
    let id = v.get("step_index")?.as_u64()?.to_string();
    let answered = || {
        v.get("tool_calls")
            .and_then(|c| c.as_array())
            .is_none_or(|c| c.is_empty())
    };
    match (v.get("status")?.as_str()?, v.get("type")?.as_str()?) {
        ("CANCELED", _) if !ended => Some(Fact::Ended {
            id: None,
            outcome: Outcome::Interrupted,
        }),
        ("DONE", "USER_INPUT") => Some(Fact::Started {
            id,
            text: string(v, "content").map(|c| agy_request(&c)),
        }),
        ("DONE", "SYSTEM_MESSAGE") if ended => Some(Fact::Started {
            id,
            text: string(v, "content"),
        }),
        ("DONE", "PLANNER_RESPONSE") if !ended && answered() => Some(Fact::Ended {
            id: None,
            outcome: Outcome::Completed,
        }),
        _ => None,
    }
}

/// What a person typed, out of the `<USER_REQUEST>` agy wraps it in,
/// ahead of the metadata it adds.
pub(crate) fn agy_request(content: &str) -> String {
    content
        .strip_prefix("<USER_REQUEST>\n")
        .and_then(|rest| rest.split_once("\n</USER_REQUEST>"))
        .map_or(content, |(request, _)| request)
        .to_string()
}

/// Where a bound session's turns are recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    /// This file, whether or not it exists yet.
    At(PathBuf),
    /// A Codex rollout not written yet: the one that appears under `root`
    /// named for the session.
    Find { root: PathBuf },
}

/// Where a harness keeps the record its turns are read from, for a bound
/// session. `None` when there is no record clank can read.
pub(crate) fn record_source(
    agent_dir: &Path,
    session: &clank_core::agent_config::Session,
    cwd: &Path,
    home: &Path,
) -> Option<Source> {
    use crate::cli::web::transcript::transcript_path;
    let recorded = session.transcript.as_deref().map(Path::new);
    let id = session.id.as_str();
    match session.tool {
        Tool::OpenCode => Some(Source::At(observed_path(agent_dir))),
        Tool::Grok => transcript_path(Tool::Grok, id, recorded, cwd, home)
            .map(|history| Source::At(history.with_file_name("events.jsonl"))),
        Tool::Codex => Some(
            transcript_path(Tool::Codex, id, recorded, cwd, home).map_or_else(
                || Source::Find {
                    root: home.join(".codex").join("sessions"),
                },
                Source::At,
            ),
        ),
        tool => transcript_path(tool, id, recorded, cwd, home).map(Source::At),
    }
}

impl Source {
    /// What to watch for this record to change, appear or be replaced.
    ///
    /// The nearest directory that exists, so creation of each missing level
    /// is seen; non-recursive except for a rollout still to be found,
    /// whose dated directory is not known in advance.
    fn watch(&self) -> WatchKey {
        let (dir, recursive) = match self {
            Source::At(path) => (path.parent().unwrap_or(path), false),
            Source::Find { root } => (root.as_path(), true),
        };
        let existing = dir.ancestors().find(|d| d.is_dir()).unwrap_or(dir);
        WatchKey {
            recursive: recursive && existing == dir,
            dir: existing.to_path_buf(),
        }
    }

    /// The record `path` is, if it is this source's.
    fn found(&self, path: &Path, session: &str) -> Option<PathBuf> {
        match self {
            Source::At(at) => (at == path).then(|| at.clone()),
            Source::Find { root } => (path.starts_with(root)
                && path.extension().is_some_and(|e| e == "jsonl")
                && path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().contains(session)))
            .then(|| path.to_path_buf()),
        }
    }
}

/// The record clank keeps for a harness that reports its own turns.
pub(crate) fn observed_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("turns.jsonl")
}

/// The windows a record is read back over at arm time, widening until the
/// latest turn's start is in view.
const BOOTSTRAP_WINDOWS: [u64; 4] = [256 * 1024, 4 * 1024 * 1024, 64 * 1024 * 1024, u64::MAX];

/// Read a record's recent turns, and keep a tail positioned at its end.
pub(crate) fn bootstrap(
    path: &Path,
    tool: Tool,
    session: &str,
) -> std::io::Result<(crate::cli::web::transcript::Tail, RecordReader, Snapshot)> {
    let mut last = None;
    for window in BOOTSTRAP_WINDOWS {
        let (tail, lines) = crate::cli::web::transcript::Tail::open(path, window)?;
        let mut reader = RecordReader::new(tool, session);
        let mut snap = Snapshot::default();
        for line in &lines {
            if let Some(fact) = reader.read(&line.text) {
                snap.apply(fact);
            }
        }
        let whole = lines.first().is_none_or(|l| l.offset == 0);
        if whole {
            // Nothing earlier to find.
            snap.unanchored = false;
            return Ok((tail, reader, snap));
        }
        if snap.latest().is_some() && !snap.unanchored {
            return Ok((tail, reader, snap));
        }
        last = Some((tail, reader, snap));
    }
    Ok(last.expect("the widest window reads the whole record"))
}

/// The latest turn `tool`'s record at `path` shows, where its start is in
/// it. For a record that holds only its own session's turns.
pub(crate) fn latest_turn(path: &Path, tool: Tool) -> Option<String> {
    let (_, _, snap) = bootstrap(path, tool, "").ok()?;
    snap.latest()
        .filter(|_| snap.anchored())
        .map(|t| t.id.clone())
}

/// How an attempt reaches the agent, where clank can do it safely.
// `CodexStart` is built only once its capability check passes and
// `transport_for` returns it; until then only tests construct it.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transport {
    /// Codex's app-server `turn/start`, only after reading that the latest
    /// turn is the failed one.
    CodexStart,
    /// A recovery helper parked on the monitor, which hands the wake to the
    /// harness and answers with a [`Reply`] on the monitor's connection.
    Helper,
    /// The wake typed into the agent's pane and submitted, with no
    /// interrupt, after a last look at its input line.
    Typed,
}

impl Transport {
    fn name(self) -> &'static str {
        match self {
            Transport::CodexStart => "codex-start",
            Transport::Helper => "helper",
            Transport::Typed => "typed",
        }
    }

    fn named(name: &str) -> Option<Transport> {
        [Transport::CodexStart, Transport::Helper, Transport::Typed]
            .into_iter()
            .find(|t| t.name() == name)
    }

    /// Why an attempt through it never reached the harness.
    fn absent(self) -> String {
        match self {
            Transport::Helper => format!("no recovery helper was there to try ({PLUGIN_GONE})"),
            t => format!("no {} was there to try", t.name()),
        }
    }
}

/// Why an episode stopped trying the transport `used` after
/// [`UNAVAILABLE_LIMIT`] absences.
fn never_there(used: Option<Transport>) -> String {
    match used {
        Some(Transport::Helper) => {
            format!("no recovery helper was there in {UNAVAILABLE_LIMIT} tries ({PLUGIN_GONE})")
        }
        _ => "its recovery transport never answered".into(),
    }
}

/// Why the episode's tries that were not sent were not, named by the
/// latest one's reason; `None` when every one found the transport `used`
/// simply absent, which [`never_there`] words.
fn not_sent(e: &Episode, used: Option<Transport>) -> Option<String> {
    let tried: Vec<Option<Unsent>> = e
        .attempts
        .iter()
        .filter(|a| a.disposition == Disposition::Unavailable)
        .map(|a| a.unsent)
        .collect();
    let last = *tried.last()?;
    let mixed = tried.iter().any(|u| *u != last);
    let n = tried.len();
    let why = match last {
        Some(u) => u.why().to_string(),
        None if !mixed => return None,
        None => used.map_or_else(|| "no transport was there to try".into(), Transport::absent),
    };
    Some(match mixed {
        false => format!("nothing was sent in {n} tries because {why}"),
        true => format!(
            "nothing was sent in {n} tries, the last because {why} and earlier ones for other reasons"
        ),
    })
}

/// What a missing helper says of OpenCode. clank's plugin parks the helper,
/// so its absence means the plugin offers none; why is not known. OpenCode
/// unloading the idle location with its plugins is one cause clank has
/// seen, and a launch from before clank disabled that unload is exposed to
/// it (crate::cli::opencode_launch).
const PLUGIN_GONE: &str = "clank's OpenCode plugin offers none: OpenCode may have unloaded \
    it with an idle location, and typing into the agent's pane reloads a location OpenCode \
    unloaded";

/// What recovery means to do: nudge an agent that stopped with work owed,
/// or retry a turn that failed on a provider error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Nudge,
    Retry,
}

impl Episode {
    fn action(&self) -> Action {
        match (self.kind, self.class.as_str()) {
            (Kind::Fallback, _) | (_, IDLE | STALL) => Action::Nudge,
            _ => Action::Retry,
        }
    }
}

/// The transport clank may use to nudge or retry an agent running `tool`,
/// or why it may not: the harness's resume candidate
/// ([`crate::cli::resume`]). Recovery never cancels a turn, so an agent with
/// none waits for a person.
pub(crate) fn transport_for(tool: Tool) -> Result<Transport, &'static str> {
    #[cfg(test)]
    if let Some(t) = tests::enabled(tool) {
        return t.ok_or(crate::cli::resume::NO_CANDIDATE);
    }
    match crate::cli::resume::candidate(tool) {
        Some(crate::cli::resume::Resume::TypedSubmit) => Ok(Transport::Typed),
        Some(crate::cli::resume::Resume::Plugin) => Ok(Transport::Helper),
        None => Err(crate::cli::resume::NO_CANDIDATE),
    }
}

/// Every turn clank has asked for in an episode.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Attempt {
    pub(crate) n: u32,
    pub(crate) claimed_at: u64,
    pub(crate) transport: String,
    /// The failed turn it retries.
    pub(crate) target: String,
    /// What the attempt submits, so its turn is recognisable: an OpenCode
    /// message id is this tag, and a wake's text carries it.
    pub(crate) tag: String,
    /// The turn the attempt started, once the transport or the record says.
    pub(crate) started: Option<String>,
    pub(crate) disposition: Disposition,
    /// Why an [`Disposition::Unavailable`] attempt was not sent, where
    /// clank knows: kept with the attempt so its escalation is told from
    /// this episode's own tries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) unsent: Option<Unsent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Disposition {
    Claimed,
    /// Accepted, not yet seen starting.
    Submitted,
    Started,
    Refused,
    /// Never reached the harness. Not an attempt; counted only so a
    /// transport absent or held back cannot keep an episode waiting
    /// forever.
    Unavailable,
    /// May or may not have reached it. Never replayed.
    Indeterminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Waiting,
    Dispatched,
    Running,
    /// Waiting for a person: latched until a reset, never re-opened by a
    /// duplicate report, a reconnect or a restart.
    Escalated,
    /// Over. Kept so the same failed turn is never opened again.
    Closed,
}

/// One failed turn's recovery, persisted as its session's
/// [`doc::Bound::Recovery`] part of the agent's state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Episode {
    pub(crate) session: String,
    /// The failed turn that opened it: its identity.
    pub(crate) opened_by: String,
    /// The failed turn a retry targets now: the opener, or the latest
    /// attempt's own failed turn.
    pub(crate) failed_turn: String,
    /// The class of `failed_turn`'s failure.
    pub(crate) class: String,
    pub(crate) attempts: Vec<Attempt>,
    /// Stored as `next_at`, the unix second of a [`Wait::At`] and nothing
    /// otherwise: a gate look is owed only by the monitor that found it,
    /// and the next one's first fold decides afresh.
    #[serde(rename = "next_at", with = "stored_wait")]
    pub(crate) wait: Wait,
    pub(crate) state: State,
    /// What the agent was told when this episode escalated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) notice: Option<String>,
    /// Deadlines at which the record could not be read.
    #[serde(default)]
    pub(crate) unobserved: u32,
    #[serde(default)]
    pub(crate) kind: Kind,
    /// A fallback's interval, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) every: Option<u64>,
    /// The roster role it was opened under: its attempts are that role's,
    /// and another role's fold or restart ends it.
    #[serde(default)]
    pub(crate) role: String,
    /// The launch it was opened under: a new one, even of the same session,
    /// ends it, whenever and however that is seen. Absent from an episode
    /// stored before launches were told apart, which keeps it as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bound: Option<Bound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) quiet: Option<Silence>,
}

/// What an episode is next decided on. Only [`Wait::At`] and [`Wait::Gate`]
/// wake the monitor's loop; an [`Wait::Event`] is woken by what already
/// wakes it, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// The gate, asked on the loop's next pass, as for a deadline that has
    /// passed: a held look whose hold may have moved. That look decides it
    /// anew, and never leaves it here.
    Gate,
    /// A fold, the record, an answer, a binding or a presentation moving
    /// the agent from where its last decision found it.
    Event,
    /// Scheduled domain work, at this unix second: an idle settle, a stall's
    /// warning or nudge, a fallback's check, an answer's or confirmation's
    /// window, an absent transport's next try.
    At(u64),
}

impl Wait {
    fn passed(self, now: u64) -> bool {
        match self {
            Wait::Gate => true,
            Wait::Event => false,
            Wait::At(at) => at <= now,
        }
    }

    pub(crate) fn at(self) -> Option<u64> {
        match self {
            Wait::At(at) => Some(at),
            Wait::Gate | Wait::Event => None,
        }
    }

    /// When the loop must look, `0` being at once.
    fn due_at(self) -> Option<u64> {
        match self {
            Wait::Gate => Some(0),
            Wait::Event => None,
            Wait::At(at) => Some(at),
        }
    }
}

mod stored_wait {
    use super::Wait;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(wait: &Wait, s: S) -> Result<S::Ok, S::Error> {
        wait.at().serialize(s)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Wait, D::Error> {
        Ok(Option::<u64>::deserialize(d)?.map_or(Wait::Event, Wait::At))
    }
}

/// A stall's quiet period, in unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Silence {
    pub(crate) since: u64,
    pub(crate) warned: Option<u64>,
}

/// One launch of an agent: its session, and when it was bound.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Bound {
    pub(crate) session: String,
    pub(crate) at: String,
}

impl Bound {
    pub(crate) fn of(session: &clank_core::agent_config::Session) -> Self {
        Bound {
            session: session.id.as_str().to_string(),
            at: session.updated_at.clone(),
        }
    }
}

/// What opened an episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    /// A turn that ended on a provider error.
    #[default]
    Failed,
    /// A turn that ended the ordinary way with work still owed, and no
    /// wait to take it.
    Idle,
    /// `recovery.blind_nudge`: work owed, and a record that cannot be read.
    Fallback,
    /// `recovery.stall_warn`: work owed, a turn running, and its record
    /// silent. Its `opened_by` is the quiet period: the record and how far
    /// it had been read.
    Stall,
}

impl Episode {
    fn spent(&self) -> usize {
        self.attempts
            .iter()
            .filter(|a| a.disposition != Disposition::Unavailable)
            .count()
    }

    fn unavailable(&self) -> usize {
        self.attempts
            .iter()
            .filter(|a| a.disposition == Disposition::Unavailable)
            .count()
    }

    fn live(&self) -> bool {
        !matches!(self.state, State::Closed)
    }

    /// Whether it is a stall still watching its quiet period: nothing it
    /// tried reached the agent, so it owns no attempt and is not followed.
    fn watches(&self) -> bool {
        self.kind == Kind::Stall && self.spent() == 0
    }

    /// Whether its [`Wait::Event`] is a look the gate owes once something
    /// moves: a waiting episode's, or a silence of its own that a hold
    /// kept past its deadline. A turn the harness or a hold owns, or a
    /// silence warned with no nudge to follow, owes none.
    fn owes_a_look(&self, stall: Option<Stall>) -> bool {
        match (self.state, watching(self)) {
            (State::Waiting, None) | (_, Some(false)) => true,
            (_, Some(true)) => stall.and_then(|s| s.nudge).is_some(),
            _ => false,
        }
    }

    /// What it is decided from moved: an [`Wait::Event`] that owes a look
    /// is owed it on the loop's next pass.
    fn moved(&mut self, stall: Option<Stall>) {
        if self.wait == Wait::Event && self.owes_a_look(stall) {
            self.wait = Wait::Gate;
        }
    }

    /// The turn after which anything new is somebody's progress: the
    /// attempt's own turn once the record has shown it, the failed turn
    /// before that.
    fn anchor(&self) -> &str {
        self.attempts
            .last()
            .filter(|a| a.disposition == Disposition::Started)
            .and_then(|a| a.started.as_deref())
            .unwrap_or(&self.failed_turn)
    }
}

/// What the monitor found when it checked the agent just now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    Go,
    /// Not yet: the agent's own question or block is pending, attendance
    /// is live, or a presentation is with its carrier.
    Hold,
    /// Not yet: a log the look reads is held by another process, so what
    /// the agent is owed is unknown until its release.
    Contended,
    /// Auto mode was turned off.
    AutoOff,
    /// The record could not be read just now, so nothing new can be ruled
    /// out.
    Unobserved,
    /// The binding moved to another session.
    SessionChanged,
    /// Nothing is owed to the agent any more.
    ObligationCleared,
}

/// A transport's answer to one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Accepted. `started` when the transport knows the turn it began.
    Submitted { started: Option<String> },
    /// The target was not idle at the failed turn when it checked.
    Refused,
    /// The transport was not there to try; nothing was sent.
    Unavailable,
    /// The transport was there and sent nothing, for this reason.
    Unsent(Unsent),
    /// No one pane named for the agent could be found to type into, and
    /// why; nothing was sent.
    NoPane(String),
    /// It may have reached the harness. Never replayed.
    Indeterminate,
}

/// Why a transport that was there sent nothing. Each is a fixed phrase:
/// nothing read from the agent's screen is ever kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Unsent {
    /// This process's build was replaced.
    StaleWriter,
    /// The repo could not be folded afresh for the last look.
    NoFold,
    /// The loop that makes the last look was gone before it answered.
    Unanswered,
    /// The last look's gate held.
    Held(Hold),
    /// The input held text.
    InputNotEmpty,
    /// The input was in the harness's shell mode.
    InputShell,
    /// The input could not be read off the screen, or no screen was read.
    InputUnreadable,
    /// The roster no longer gives the pane the tool it was found running.
    ToolChanged,
    /// The agent's role could not be resolved.
    NoRole,
    /// Recovery no longer stood behind the attempt: another attempt, turn,
    /// launch, role or work since it was claimed.
    NotCurrent,
    /// No pane named for the agent was found.
    NoPane,
    /// The keys were never written to the pane.
    KeysNotSent,
}

impl Unsent {
    pub(crate) fn why(self) -> &'static str {
        match self {
            Unsent::StaleWriter => "clank stood down for an update",
            Unsent::NoFold => "clank could not read the repo afresh to look before sending",
            Unsent::Unanswered => "the monitor closed before it could look before sending",
            Unsent::Held(h) => h.why(),
            Unsent::InputNotEmpty => "its input box was not empty",
            Unsent::InputShell => "its input box was in shell mode",
            Unsent::InputUnreadable => "its screen was not a prompt clank can read",
            Unsent::ToolChanged => "its pane is now given another tool",
            Unsent::NoRole => "its role could not be resolved",
            Unsent::NotCurrent => "the attempt was no longer current when clank looked",
            Unsent::NoPane => "its pane could not be found",
            Unsent::KeysNotSent => "the keys could not be sent to its pane",
        }
    }
}

/// Which gate held a last look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Hold {
    /// The agent's config could not be read, so whose the attempt is
    /// cannot be told.
    ConfigUnreadable,
    /// The agent is unbound, or bound to another session.
    Binding,
    AutoOff,
    /// A presentation is with its carrier, or a report awaits its verdict.
    Delivering,
    /// A repository block withholds everything the agent is owed.
    Block,
    /// Its own harness question is pending.
    Question,
    /// An attendance quiets what it is owed.
    Attendance,
    /// A log the look reads was held by another process.
    Contended,
}

impl Gate {
    /// The gate a detailed look comes to.
    pub(crate) fn of(look: Result<(), Hold>) -> Gate {
        look.map_or_else(Hold::gate, |()| Gate::Go)
    }
}

impl Hold {
    pub(crate) fn why(self) -> &'static str {
        match self {
            Hold::ConfigUnreadable => "its agent config could not be read",
            Hold::Binding => "its binding changed",
            Hold::AutoOff => "auto mode was off",
            Hold::Delivering => "its work was already being delivered",
            Hold::Block => "a block was pending",
            Hold::Question => "its own question was pending",
            Hold::Attendance => "it was attending to something it declared",
            Hold::Contended => "a log clank reads was held by another process",
        }
    }

    /// The decision's coarser view of the same hold.
    pub(crate) fn gate(self) -> Gate {
        match self {
            Hold::ConfigUnreadable | Hold::Binding => Gate::SessionChanged,
            Hold::AutoOff => Gate::AutoOff,
            Hold::Contended => Gate::Contended,
            Hold::Delivering | Hold::Block | Hold::Question | Hold::Attendance => Gate::Hold,
        }
    }
}

impl Answer {
    /// Why it sent nothing, where it says: `None` for a transport simply
    /// not there.
    fn unsent(&self) -> Option<Unsent> {
        match self {
            Answer::Unsent(why) => Some(*why),
            Answer::NoPane(_) => Some(Unsent::NoPane),
            Answer::Submitted { .. }
            | Answer::Refused
            | Answer::Unavailable
            | Answer::Indeterminate => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    Dispatch { n: u32, tag: String, target: String },
}

/// `recovery.blind_nudge` for an agent whose record cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fallback {
    /// The stuck interval: the agent's owed work, by its items' stable
    /// identities. Different work is a different interval.
    pub(crate) identity: String,
    pub(crate) every: u64,
}

/// `recovery.stall_warn` and `recovery.stall_nudge`, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stall {
    pub(crate) warn: u64,
    /// `None` warns and never nudges.
    pub(crate) nudge: Option<u64>,
}

/// What a decision needs besides the episode and the snapshot.
#[derive(Clone)]
pub(crate) struct Ctx<'a> {
    pub(crate) now: u64,
    pub(crate) session: &'a str,
    pub(crate) tool: Tool,
    /// How a nudge or a retry reaches the agent, or why it cannot.
    pub(crate) transport: Result<Transport, &'static str>,
    /// What the monitor found when it checked, where it checked.
    pub(crate) gate: Option<Gate>,
    /// The reason the last fold gave to keep hands off: manual mode, the
    /// agent's own question or block, or attendance.
    pub(crate) hold: Option<crate::cli::agent_state::HandsOff>,
    /// When the presentation carrying owed work to the agent stops
    /// counting as a delivery.
    pub(crate) in_flight_until: Option<u64>,
    /// Something is owed to the agent.
    pub(crate) obligated: bool,
    /// No waiter of its session is connected to take what it is owed, by
    /// the monitor's connection table. It needs no settle here: it only
    /// ever keeps clank's hands off, and is never a reason to send.
    pub(crate) no_waiter: bool,
    /// Its record is being read, and shows where its turns stand.
    pub(crate) readable: bool,
    /// Its latest turn ended at a Stop its harness would have dropped a
    /// continuation of: nothing clank sends reaches it before a person's
    /// next message.
    pub(crate) capped: bool,
    pub(crate) fallback: Option<Fallback>,
    /// The agent's roster role.
    pub(crate) role: &'a str,
    /// The launch the agent is bound to.
    pub(crate) bound: Option<Bound>,
    /// The highest attempt number ever issued to this agent, in any
    /// episode or interval: a claim continues past it, so no two attempts,
    /// their answers, tags or history share an identity.
    pub(crate) issued: u32,
    pub(crate) stall: Option<Stall>,
    /// The record being read and how far: a stall's quiet period.
    pub(crate) period: Option<String>,
    /// Since when that period has been silent with work owed, in unix
    /// seconds, by what is on disk: never by when a monitor first looked.
    pub(crate) quiet_since: Option<u64>,
    /// Something it is decided from moved since its last decision: only
    /// then does a fold ask again the gate an [`Wait::Event`] owes a look.
    pub(crate) moved: bool,
}

/// How long a claimed attempt has for its transport to answer.
pub(crate) const ANSWER_WITHIN: u64 = 60;
/// How long a submitted attempt has to show up in the record.
pub(crate) const CONFIRM_WITHIN: u64 = 120;
/// How long an absent transport is given before it is tried again, and how
/// many absences an episode tolerates: a bounded retry, since nothing clank
/// watches marks a transport's return.
const UNAVAILABLE_WAIT: u64 = 60;
const UNAVAILABLE_LIMIT: usize = 3;
/// How long a decision may go unstored before it is reported.
const REPORT_WITHIN: u64 = 5 * 60;
/// The waits before an idle agent's nudges: a minute for its state to
/// settle and two more, then fifteen after a nudged turn that took nothing
/// up.
const IDLE_WAITS: &[u64] = &[180, 900];
pub(crate) const IDLE: &str = "idle";
pub(crate) const FALLBACK: &str = "fallback";
pub(crate) const STALL: &str = "stall";
/// A blind nudge's checks that found nothing to send to, and the longest
/// it waits between them.
const FALLBACK_CHECKS: usize = 5;
const FALLBACK_CEILING: u64 = 4 * 3600;

/// Why an agent whose latest turn ended at agy's continuation cap waits
/// for a person.
pub(crate) const CONTINUATION_CAP: &str = "agy's continuation cap";

/// The turn an idle episode is about when the record shows none: the
/// agent has sat at its prompt since it was bound.
pub(crate) const AT_PROMPT: &str = "at-prompt";

/// Where an agent stands, decided once per look from its record and what
/// the fold said of it. Recovery acts on this and the published case is
/// read from it, so a row cannot say one thing while a nudge does another.
///
/// There is no standing for "none of these": an agent that is owed work is
/// held for a reason that is named, has a delivery inside its bound, is
/// being retried by its own harness, or is to be recovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    HandsOff(crate::cli::agent_state::HandsOff),
    /// A presentation is with its carrier until this unix second.
    BeingDelivered(u64),
    /// The harness is retrying the latest turn itself.
    Retrying,
    /// An episode must be carrying this out.
    Recover(Trigger),
}

/// What an episode is opened for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Trigger {
    Failed {
        turn: String,
        class: String,
    },
    /// The turn that ended with work owed, or [`AT_PROMPT`].
    Idle {
        turn: String,
    },
    Stall {
        turn: String,
        period: String,
        since: u64,
    },
    Fallback(Fallback),
}

/// The agent's [`Standing`], or `None` when nothing is owed and nothing
/// failed. In order: a reason the fold gave to keep hands off, an
/// interrupted turn, a delivery inside its bound, then what the record
/// calls for.
///
/// A turn that is over is recovered as idle at once, whoever said it was
/// over. With no waiter connected and no way to resume the harness, clank
/// keeps its hands off: a missing waiter is no permission to type.
pub(crate) fn standing(snap: &Snapshot, ctx: &Ctx) -> Option<Standing> {
    use crate::cli::agent_state::HandsOff;
    if let Some(why) = &ctx.hold {
        return Some(Standing::HandsOff(why.clone()));
    }
    let latest = snap.latest().filter(|_| ctx.readable);
    if latest.is_some_and(|t| t.outcome == Outcome::Interrupted) {
        return ctx
            .obligated
            .then_some(Standing::HandsOff(HandsOff::Interrupted));
    }
    if let Some(until) = ctx.in_flight_until.filter(|until| ctx.now < *until) {
        return Some(Standing::BeingDelivered(until));
    }
    if latest.is_some_and(|t| t.retrying) {
        return Some(Standing::Retrying);
    }
    if let Some(TurnRec {
        id,
        outcome: Outcome::Failed(class),
        ..
    }) = latest
    {
        return Some(Standing::Recover(Trigger::Failed {
            turn: id.clone(),
            class: class.clone(),
        }));
    }
    if !ctx.obligated {
        return None;
    }
    let blind = || match &ctx.fallback {
        Some(f) => Standing::Recover(Trigger::Fallback(f.clone())),
        None => Standing::HandsOff(HandsOff::BlindNudgeOff),
    };
    if !ctx.readable {
        return Some(blind());
    }
    if ctx.capped {
        return Some(Standing::HandsOff(HandsOff::WaitingForYou(
            CONTINUATION_CAP.into(),
        )));
    }
    let idle = |turn: &str| match (ctx.no_waiter, ctx.transport) {
        (true, Err(why)) => Standing::HandsOff(HandsOff::CannotResume(why.to_string())),
        _ => Standing::Recover(Trigger::Idle {
            turn: turn.to_string(),
        }),
    };
    Some(match latest {
        None => idle(AT_PROMPT),
        Some(t) if t.outcome == Outcome::Running => match (ctx.stall, &ctx.period, ctx.quiet_since)
        {
            (None, _, _) => Standing::HandsOff(HandsOff::StallWarnOff),
            (Some(_), Some(period), Some(since)) => Standing::Recover(Trigger::Stall {
                turn: t.id.clone(),
                period: period.clone(),
                since,
            }),
            // A silence that cannot be timed is a record that cannot be
            // read for this purpose.
            (Some(_), _, _) => blind(),
        },
        Some(t) => idle(&t.id),
    })
}

/// The episode the agent's current state calls for.
///
/// Decided from the whole snapshot, so a batch that read a failure and a
/// person's next turn together decides once, on the person's turn. Effects
/// describe the resulting state only.
#[cfg(test)]
pub(crate) fn decide(
    prev: Option<Episode>,
    snap: &Snapshot,
    ctx: &Ctx,
) -> (Option<Episode>, Vec<Effect>) {
    decide_as(prev, snap, ctx, standing(snap, ctx).as_ref())
}

/// [`decide`] for a [`Standing`] already taken of this snapshot and
/// context. Whatever the standing calls to be recovered has an episode
/// when this returns: one that is waiting, out, or latched for a person.
fn decide_as(
    prev: Option<Episode>,
    snap: &Snapshot,
    ctx: &Ctx,
    standing: Option<&Standing>,
) -> (Option<Episode>, Vec<Effect>) {
    use crate::cli::agent_state::HandsOff;
    if matches!(
        ctx.gate,
        Some(Gate::SessionChanged | Gate::ObligationCleared)
    ) {
        // Nothing is stuck any more. Forgotten rather than closed: if the
        // same failed turn is stuck again later, it is a new episode.
        return (None, Vec::new());
    }
    // What the monitor found just now stands; otherwise the standing's own
    // hold does, over a look that found nothing in the way. A policy that
    // is off holds nothing: it opens no episode, and one already live for
    // an earlier state of the record runs out by its own rules.
    let gate = match (ctx.gate, standing) {
        (Some(Gate::Contended), _) => Some(Gate::Hold),
        (Some(g @ (Gate::Hold | Gate::AutoOff)), _) => Some(g),
        (g, Some(Standing::HandsOff(HandsOff::StallWarnOff | HandsOff::BlindNudgeOff))) => g,
        (_, Some(Standing::HandsOff(HandsOff::AutoOff))) => Some(Gate::AutoOff),
        (_, Some(Standing::HandsOff(_) | Standing::BeingDelivered(_))) => Some(Gate::Hold),
        (g, _) => g,
    };
    let ctx = &Ctx {
        gate,
        ..ctx.clone()
    };
    let quiet = quiet_period(standing);
    // An episode is its session's and its role's: another role owes other
    // work, so what was armed for the old one is over, however late the
    // change is seen.
    let mut ep = prev
        .filter(|e| e.session == ctx.session && e.role == ctx.role)
        .filter(|e| e.bound.is_none() || e.bound == ctx.bound)
        .filter(|e| e.kind != Kind::Fallback || fallback_stands(e, ctx))
        // A stall that has nudged owns that attempt and its turn, as any
        // episode does; one still watching is only its quiet period.
        .filter(|e| !e.watches() || quiet == Some(&e.opened_by));

    if let Some(e) = ep
        .as_mut()
        .filter(|e| e.live() && e.kind != Kind::Fallback && !e.watches())
    {
        follow(e, snap, ctx);
        watch(e, standing, ctx);
    }
    // Opened from where the agent stands, whatever its last turn's
    // outcome: an episode that is over leaves the agent to be recovered
    // afresh while it is still owed work.
    if let Some(Standing::Recover(trigger)) = standing
        && ep.as_ref().is_none_or(|e| !e.live())
    {
        ep = match trigger {
            Trigger::Failed { turn, class } => {
                Some(opened(Kind::Failed, turn.clone(), class.clone(), ctx))
            }
            Trigger::Idle { turn } => Some(opened(Kind::Idle, turn.clone(), IDLE.into(), ctx)),
            Trigger::Fallback(f) => Some(Episode {
                kind: Kind::Fallback,
                every: Some(f.every),
                wait: Wait::At(ctx.now + f.every),
                ..blank(f.identity.clone(), String::new(), FALLBACK.into(), ctx)
            }),
            Trigger::Stall {
                turn,
                period,
                since,
            } => Some(Episode {
                kind: Kind::Stall,
                wait: ctx
                    .stall
                    .map_or(Wait::Event, |stall| Wait::At(since + stall.warn)),
                quiet: Some(Silence {
                    since: *since,
                    warned: None,
                }),
                ..blank(period.clone(), turn.clone(), STALL.into(), ctx)
            }),
        };
    }

    let mut effects = Vec::new();
    if let Some(e) = ep.as_mut().filter(|e| e.live()) {
        match (ctx.gate, e.state, e.wait) {
            // Held: nothing looks again until what the hold is decided
            // from moves. A silence's windows are its record's clock,
            // which no hold moves, so one still ahead stands.
            (Some(Gate::Hold | Gate::AutoOff), State::Waiting | State::Running, wait) => {
                if e.quiet.is_none() || wait.passed(ctx.now) {
                    e.wait = Wait::Event
                }
            }
            (None, _, Wait::Event) if ctx.moved => e.moved(ctx.stall),
            _ => effects.extend(due(e, snap, ctx)),
        }
    }
    (ep, effects)
}

/// Keep the turn `e`'s own attempt started under the watch any open turn
/// is under, by the episode that started it: no second episode is opened
/// for its silence, so its spent budget and its latches stand.
///
/// While that turn is the open, silent one the standing describes, the
/// episode carries the silence's clock and a deadline at the stall window.
/// Where the harness or a hold owns the agent it carries neither. Anywhere
/// else the turn cannot be watched: what it was waiting on stands, and the
/// record, the binding or the session moving is what decides it again.
fn watch(e: &mut Episode, standing: Option<&Standing>, ctx: &Ctx) {
    if e.state != State::Running {
        if e.class != STALL {
            e.quiet = None;
        }
        return;
    }
    match standing {
        Some(Standing::Recover(Trigger::Stall { turn, since, .. })) if turn == e.anchor() => {
            if e.quiet.as_ref().is_none_or(|q| q.since != *since) {
                e.quiet = Some(Silence {
                    since: *since,
                    warned: None,
                });
                e.wait = ctx
                    .stall
                    .map_or(Wait::Event, |stall| Wait::At(since + stall.warn));
            }
        }
        Some(Standing::Retrying | Standing::HandsOff(_) | Standing::BeingDelivered(_)) => {
            e.quiet = None;
            e.wait = Wait::Event;
        }
        _ => e.quiet = None,
    }
}

/// The quiet period a stall watches, while the standing calls for one. A
/// hold leaves it watched: the agent moving moves the period, which is
/// another one.
fn quiet_period(standing: Option<&Standing>) -> Option<&String> {
    match standing {
        Some(Standing::Recover(Trigger::Stall { period, .. })) => Some(period),
        _ => None,
    }
}

/// Whether the record still shows, as the agent's latest state, the turn
/// `e` is about: that turn, ended as `e` recovers from, or no turn at all
/// for an agent recovered at its prompt.
fn stands(e: &Episode, snap: &Snapshot) -> bool {
    match (
        e.failed_turn.as_str(),
        snap.latest().filter(|_| snap.anchored()),
    ) {
        (AT_PROMPT, latest) => latest.is_none(),
        (id, Some(t)) => t.id == id && e.targets(&t.outcome) && !t.retrying,
        (_, None) => false,
    }
}

/// Whether a fallback episode still describes the agent: its record still
/// unreadable and its work the same. Otherwise it is over, and forgotten.
fn fallback_stands(e: &Episode, ctx: &Ctx) -> bool {
    !ctx.readable
        && ctx
            .fallback
            .as_ref()
            .is_some_and(|f| f.identity == e.opened_by)
}

impl Episode {
    /// The wait before the next attempt, or why there is none. A failure
    /// keeps its class's budget; an idle episode has its own, and a nudged
    /// turn that fails spends from both, so switching refunds nothing.
    fn next_wait(&self) -> Result<u64, &'static str> {
        let spent = self.spent();
        let budget = match self.class.as_str() {
            IDLE => IDLE_WAITS,
            class => retries(class),
        };
        if budget.is_empty() {
            return Err("this kind of failure needs a person");
        }
        let idle_left = self.kind != Kind::Idle || spent < IDLE_WAITS.len();
        match budget.get(spent) {
            Some(wait) if idle_left => Ok(*wait),
            _ if self.kind == Kind::Idle => Err("nudging did not get it going"),
            _ => Err("retrying did not recover it"),
        }
    }

    /// The outcome a turn must have to be what this episode is about.
    fn targets(&self, outcome: &Outcome) -> bool {
        match self.class.as_str() {
            IDLE => *outcome == Outcome::Completed,
            STALL => *outcome == Outcome::Running,
            _ => matches!(outcome, Outcome::Failed(_)),
        }
    }
}

fn blank(opened_by: String, turn: String, class: String, ctx: &Ctx) -> Episode {
    Episode {
        session: ctx.session.to_string(),
        opened_by,
        failed_turn: turn,
        class,
        attempts: Vec::new(),
        wait: Wait::Event,
        state: State::Waiting,
        notice: None,
        unobserved: 0,
        kind: Kind::Failed,
        every: None,
        role: ctx.role.to_string(),
        bound: ctx.bound.clone(),
        quiet: None,
    }
}

fn opened(kind: Kind, id: String, class: String, ctx: &Ctx) -> Episode {
    let mut e = Episode {
        kind,
        ..blank(id.clone(), id, class, ctx)
    };
    // An idle agent is given its settle period first, transport or not: a
    // turn's end is read moments before the Stop hook parks it.
    if let (Kind::Failed, Err(why)) = (kind, ctx.transport) {
        escalate(&mut e, ctx, why);
        return e;
    }
    match e.next_wait() {
        Err(why) => escalate(&mut e, ctx, why),
        Ok(wait) => e.wait = Wait::At(ctx.now + wait),
    }
    e
}

fn escalate(e: &mut Episode, ctx: &Ctx, why: &str) {
    let tool = ctx.tool.as_str();
    let what = match e.kind {
        Kind::Failed => format!("{tool}'s turn failed ({})", e.class),
        Kind::Idle if e.class == IDLE => format!("{tool} is idle with pending work"),
        Kind::Idle => format!("{tool}'s nudged turn failed ({})", e.class),
        Kind::Fallback => format!("{tool} has pending work and its record cannot be read"),
        Kind::Stall => format!("{tool} has pending work and its running turn went silent"),
    };
    e.notice = Some(format!(
        "{what} and {why}; its pending work is waiting for you"
    ));
    e.state = State::Escalated;
    e.wait = Wait::Event;
}

/// What the record shows an episode about a turn, in the record's order.
#[derive(Debug, Clone, Copy)]
enum Seen<'a> {
    /// The latest attempt's own turn began: the episode owns it.
    Mine(&'a TurnRec),
    /// A turn began that the episode cannot call its own.
    Stranger(&'a TurnRec),
    /// Where the newest turn the episode owns stands now.
    Owned(&'a TurnRec),
}

/// Bring a live episode up to what the record now says.
///
/// An episode owns the turn it was opened for and every turn its attempts
/// started. Each turn begun since the newest of those is either the latest
/// attempt's, and so joins them, or a stranger's; then the newest owned
/// turn is looked at as it stands. [`step`] says what each means.
fn follow(e: &mut Episode, snap: &Snapshot, ctx: &Ctx) {
    for turn in snap.after(e.anchor()) {
        let seen = match e.attempts.last().is_some_and(|a| a.made(turn)) {
            true => Seen::Mine(turn),
            false => Seen::Stranger(turn),
        };
        if !step(e, seen, ctx) {
            return;
        }
    }
    if let Some(turn) = snap.find(e.anchor()) {
        step(e, Seen::Owned(turn), ctx);
    }
}

/// One transition of an episode on what the record shows it. Whether the
/// turns after this one are still to be looked at.
///
/// Only two things end an episode here. A stranger's turn does: a person
/// or the harness took the agent back. And an owned turn that finished
/// with nothing left owed does: there is nothing to recover. Every other
/// outcome of an owned turn, its failing, its ending with work still owed,
/// its being stopped, moves the episode on inside itself, so its attempts,
/// its uncertainty and a latch for a person all stand: a turn clank
/// started never buys the agent a new budget by ending badly.
fn step(e: &mut Episode, seen: Seen, ctx: &Ctx) -> bool {
    let turn = match seen {
        Seen::Mine(turn) => {
            // Whenever it shows up: a late one after an escalation is
            // still the uncertain attempt, never a reset.
            if let Some(a) = e.attempts.last_mut() {
                a.started = Some(turn.id.clone());
                a.disposition = Disposition::Started;
            }
            if e.state == State::Dispatched {
                e.state = State::Running;
                e.wait = Wait::Event;
            }
            return true;
        }
        Seen::Stranger(turn) => {
            return match e.attempts.last() {
                // Until the transport answers, this may be the attempt's
                // own turn under an id only the answer will name.
                Some(a)
                    if e.state == State::Dispatched && a.disposition == Disposition::Claimed =>
                {
                    false
                }
                // May be the attempt's turn under an id nobody named. Only
                // its finishing proves the agent is going again; its
                // failing must not buy a fresh budget.
                Some(a) if a.disposition == Disposition::Indeterminate && a.started.is_none() => {
                    let finished =
                        matches!(turn.outcome, Outcome::Completed | Outcome::Interrupted);
                    if finished {
                        close(e);
                    }
                    !finished
                }
                _ => {
                    close(e);
                    false
                }
            };
        }
        Seen::Owned(turn) => turn,
    };
    let class = match (&turn.outcome, e.state) {
        (Outcome::Running, _) => return false,
        (Outcome::Completed | Outcome::Interrupted, _) if !ctx.obligated => {
            close(e);
            return false;
        }
        (Outcome::Failed(class), State::Running) => class.clone(),
        // Ended with the work still owed and no wait to take it: an idle
        // agent, on what is left of this episode's budget.
        (Outcome::Completed, State::Running) => IDLE.to_string(),
        (Outcome::Completed, State::Waiting) if e.class != IDLE => IDLE.to_string(),
        // A person stopped it: held as any interrupted turn is, until a
        // turn of theirs takes the agent back.
        (Outcome::Interrupted, State::Running) => {
            e.failed_turn = turn.id.clone();
            e.state = State::Waiting;
            e.wait = Wait::Event;
            return false;
        }
        // Already decided: waiting for the next attempt, or latched for a
        // person, whom a late end of a turn clank started changes nothing
        // for. Or an attempt is out: it queues behind the turn it was sent
        // over, whose end is its own start about to happen.
        _ => return false,
    };
    e.failed_turn = turn.id.clone();
    e.class = class;
    match e.next_wait() {
        _ if ctx.transport.is_err() => {
            let why = ctx.transport.expect_err("checked");
            escalate(e, ctx, why)
        }
        Ok(wait) => {
            e.state = State::Waiting;
            e.wait = Wait::At(ctx.now + wait);
        }
        Err(why) => escalate(e, ctx, why),
    }
    false
}

impl Attempt {
    /// Whether `turn` is the one this attempt started, by the evidence the
    /// attempt left: the id its transport named, its tag as the message id,
    /// or its tag in the wake's text. An attempt that never reached the
    /// harness made nothing.
    fn made(&self, turn: &TurnRec) -> bool {
        !matches!(
            self.disposition,
            Disposition::Unavailable | Disposition::Refused
        ) && (self.started.as_deref() == Some(turn.id.as_str())
            || self.tag == turn.id
            // Delimited, so attempt 1's tag is not read in attempt 12's.
            || turn
                .text
                .as_deref()
                .is_some_and(|t| t.contains(&format!("({})", self.tag))))
    }
}

fn close(e: &mut Episode) {
    e.state = State::Closed;
    e.wait = Wait::Event;
}

/// Whatever a passed deadline or an owed gate look calls for: a retry, a
/// warning, or the end of a wait. Only the look that asked the gate just
/// now acts on one; a fold's look leaves it owed to that look.
fn due(e: &mut Episode, snap: &Snapshot, ctx: &Ctx) -> Option<Effect> {
    if !e.wait.passed(ctx.now) {
        return None;
    }
    if e.state == State::Dispatched {
        let why = match e.attempts.last_mut() {
            Some(a) if a.disposition == Disposition::Claimed => "a retry was never answered",
            _ => "a retry was never seen to start",
        };
        if let Some(a) = e.attempts.last_mut() {
            a.disposition = Disposition::Indeterminate;
        }
        escalate(e, ctx, why);
        return None;
    }
    let gate = ctx.gate?;
    match e.state {
        State::Waiting if e.watches() => {
            if gate != Gate::Go {
                e.wait = Wait::Event;
                return None;
            }
            if let Some(q) = e.quiet.as_mut().filter(|q| q.warned.is_none()) {
                q.warned = Some(ctx.now);
                e.wait = nudge_wait(ctx);
                return None;
            }
            let Ok(transport) = ctx.transport.map_err(|why| escalate(e, ctx, why)) else {
                return None;
            };
            Some(claim(e, transport, ctx))
        }
        // Its record is unreadable by definition, so that is no reason to
        // wait.
        State::Waiting if e.kind == Kind::Fallback => {
            let Ok(transport) = ctx.transport.map_err(|why| escalate(e, ctx, why)) else {
                return None;
            };
            Some(claim(e, transport, ctx))
        }
        State::Waiting => {
            if gate == Gate::Unobserved {
                unobserved(e, ctx, "its record could not be read to retry it safely");
                return None;
            }
            let Ok(transport) = ctx.transport.map_err(|why| escalate(e, ctx, why)) else {
                return None;
            };
            if !stands(e, snap) {
                e.wait = Wait::Event;
                return None;
            }
            Some(claim(e, transport, ctx))
        }
        // Its own attempt's turn is open: a silence to warn of and then
        // nudge, once, or a turn it can no longer see.
        State::Running => match (gate, e.quiet.as_ref().map(|q| q.warned.is_some())) {
            (Gate::Go, Some(false)) => {
                if let Some(q) = e.quiet.as_mut() {
                    q.warned = Some(ctx.now);
                }
                e.wait = nudge_wait(ctx);
                None
            }
            (Gate::Go, Some(true)) => {
                if e.class == STALL {
                    escalate(e, ctx, "its turn went silent again after clank nudged it");
                    return None;
                }
                let Ok(transport) = ctx.transport.map_err(|why| escalate(e, ctx, why)) else {
                    return None;
                };
                e.failed_turn = e.anchor().to_string();
                e.class = STALL.into();
                Some(claim(e, transport, ctx))
            }
            _ => {
                unobserved(
                    e,
                    ctx,
                    "its record could not be read to follow the turn clank started",
                );
                None
            }
        },
        State::Dispatched | State::Escalated | State::Closed => None,
    }
}

/// A look that could not see what it needed: counted, and after
/// [`UNAVAILABLE_LIMIT`] of them latched for a person; until then the
/// record moving is what looks again.
fn unobserved(e: &mut Episode, ctx: &Ctx, why: &str) {
    e.unobserved += 1;
    if e.unobserved as usize >= UNAVAILABLE_LIMIT {
        escalate(e, ctx, why);
    } else {
        e.wait = Wait::Event;
    }
}

/// After a stall's warning: its nudge's window, or nothing with
/// `recovery.stall_nudge` off.
fn nudge_wait(ctx: &Ctx) -> Wait {
    ctx.stall
        .and_then(|s| s.nudge)
        .map_or(Wait::Event, |n| Wait::At(ctx.now + n))
}

/// Claim the next attempt, durably before anything is sent.
fn claim(e: &mut Episode, transport: Transport, ctx: &Ctx) -> Effect {
    let n = e
        .attempts
        .iter()
        .map(|a| a.n)
        .chain([ctx.issued])
        .max()
        .unwrap_or(0)
        + 1;
    let tag = format!("clank-recovery-{}-{n}", e.opened_by);
    e.attempts.push(Attempt {
        n,
        claimed_at: ctx.now,
        transport: transport.name().into(),
        target: e.failed_turn.clone(),
        tag: tag.clone(),
        started: None,
        disposition: Disposition::Claimed,
        unsent: None,
    });
    e.state = State::Dispatched;
    e.wait = Wait::At(ctx.now + ANSWER_WITHIN);
    Effect::Dispatch {
        n,
        tag,
        target: e.failed_turn.clone(),
    }
}

/// A blind nudge's wait before its next check: its interval, doubled for
/// each check that found nothing to send to, up to four hours.
fn fallback_wait(e: &Episode) -> u64 {
    e.every
        .unwrap_or(FALLBACK_CEILING)
        .saturating_mul(1 << e.unavailable().min(16))
        .min(FALLBACK_CEILING)
}

/// A transport's answer, applied only to the attempt it was given.
pub(crate) fn answered(mut e: Episode, n: u32, answer: Answer, ctx: &Ctx) -> Episode {
    let current = e.state == State::Dispatched
        && e.attempts
            .last()
            .is_some_and(|a| a.n == n && a.disposition == Disposition::Claimed);
    if !current {
        return e;
    }
    let a = e.attempts.last_mut().expect("checked");
    let used = Transport::named(&a.transport);
    match answer {
        Answer::Submitted { started } => {
            a.disposition = Disposition::Submitted;
            a.started = started;
            if e.kind == Kind::Fallback {
                // With its record unreadable nothing can confirm it, so it
                // is never sent again in this interval.
                escalate(
                    &mut e,
                    ctx,
                    "a blind nudge was sent that clank cannot see the outcome of",
                );
            } else {
                e.wait = Wait::At(a.claimed_at + CONFIRM_WITHIN);
            }
        }
        // Latched, not closed: the transport looked and found the agent
        // somewhere the record has not shown, so nothing more is sent
        // until the record moves.
        Answer::Refused => {
            a.disposition = Disposition::Refused;
            escalate(
                &mut e,
                ctx,
                "it was not where clank left it when clank went to act",
            );
        }
        Answer::Unavailable | Answer::NoPane(_) | Answer::Unsent(_) if e.kind == Kind::Fallback => {
            a.disposition = Disposition::Unavailable;
            a.unsent = answer.unsent();
            if e.unavailable() >= FALLBACK_CHECKS {
                let never = "a blind nudge never found it ready to take one";
                let why =
                    not_sent(&e, used).map_or_else(|| never.into(), |s| format!("{never}: {s}"));
                escalate(&mut e, ctx, &why);
            } else {
                e.state = State::Waiting;
                e.wait = Wait::At(ctx.now + fallback_wait(&e));
            }
        }
        Answer::Unavailable | Answer::NoPane(_) | Answer::Unsent(_) => {
            a.disposition = Disposition::Unavailable;
            a.unsent = answer.unsent();
            if e.unavailable() >= UNAVAILABLE_LIMIT {
                let why = not_sent(&e, used).unwrap_or_else(|| never_there(used));
                escalate(&mut e, ctx, &why);
            } else {
                e.state = State::Waiting;
                e.wait = Wait::At(ctx.now + UNAVAILABLE_WAIT);
            }
        }
        Answer::Indeterminate => {
            a.disposition = Disposition::Indeterminate;
            escalate(&mut e, ctx, "a retry may or may not have reached it");
        }
    }
    e
}

/// What one fold told recovery: the facts of each bound agent it could
/// read, and the bound agents it could not, whose standing stays as the
/// last fold left it, deciding nothing.
#[derive(Debug, Default)]
pub(crate) struct Observed {
    pub(crate) facts: Vec<Facts>,
    pub(crate) unknown: std::collections::BTreeSet<clank_core::ids::AgentLabel>,
}

impl From<Vec<Facts>> for Observed {
    fn from(facts: Vec<Facts>) -> Self {
        Observed {
            facts,
            unknown: Default::default(),
        }
    }
}

/// What the monitor knows about one roster agent at a fold.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    pub(crate) author: clank_core::ids::AgentLabel,
    pub(crate) agent_dir: PathBuf,
    pub(crate) session: clank_core::agent_config::Session,
    pub(crate) auto: bool,
    /// What it is owed, and what of that reached its bound session.
    pub(crate) ledger: crate::cli::ledger::Ledger,
    /// Its roster role.
    pub(crate) role: String,
    /// The stable identities of the work it owes.
    pub(crate) work: Vec<String>,
    /// `recovery.blind_nudge`, in seconds; `None` is `off`.
    pub(crate) blind_nudge: Option<u64>,
    /// `None` when `recovery.stall_warn` is `off`.
    pub(crate) stall: Option<Stall>,
    /// Work it attends quiets everything it is owed and has received.
    pub(crate) attended: bool,
    /// The repository question holding an otherwise idle agent. When unrelated
    /// work is owed, the ledger governs recovery and this is absent.
    pub(crate) blocked_on: Option<String>,
    /// The agent is waiting on a question it asked: its record is read for
    /// what ends it, whether or not the agent owes anything. A cancelled
    /// question has no hook and no Stop, only its result in the record.
    pub(crate) asking: bool,
    pub(crate) projection: Projection,
}

/// What the monitor's turn custody publishes of an agent, beside what
/// recovery knows of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Projection {
    pub(crate) attended: Vec<crate::cli::agent_state::Attended>,
    /// The pending question's header.
    pub(crate) asking: Option<String>,
    pub(crate) repeated: Option<u32>,
    pub(crate) unwatched: Option<clank_core::turn_policy::Unwatched>,
    /// The Stop its hook last reported, durable in its turn state.
    pub(crate) stopped: Option<clank_core::turn_policy::Stopped>,
}

/// A deliverer the monitor holds a connection from, for the `tool` and
/// `session` it said it holds. It is an agent's waiter only while those
/// are what the agent is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Waiter {
    pub(crate) tool: Tool,
    pub(crate) session: String,
    /// Unix seconds: when its connection was admitted.
    pub(crate) since: u64,
    /// The build it said it runs.
    pub(crate) build: Option<String>,
}

/// The monitor's connection table, as recovery is told it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Waiters {
    /// Every deliverer connected under each label, oldest first, whatever
    /// binding it holds.
    pub(crate) connected: std::collections::BTreeMap<clank_core::ids::AgentLabel, Vec<Waiter>>,
    /// The monitor has served long enough that a waiter still alive would
    /// have reached it: only then is a missing connection a missing
    /// waiter.
    pub(crate) settled: bool,
}

/// What the monitor must do for an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    Dispatch {
        author: clank_core::ids::AgentLabel,
        /// The attempt, as the episode knows it: answers must name it.
        attempt: AttemptRef,
        transport: Transport,
        tag: String,
        target: String,
        /// What it submits.
        text: String,
    },

    /// Watch, or stop watching, where a record lives.
    Watch(WatchKey),
    Unwatch(WatchKey),
}

/// A directory watched for a record's changes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WatchKey {
    pub(crate) dir: PathBuf,
    pub(crate) recursive: bool,
}

/// What a record watch saw.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RecordEvent {
    /// Something under the watch changed: `path`, or the watched directory
    /// itself once the watch is in place.
    Changed { watch: WatchKey, path: PathBuf },
    /// The watch could not be set up, or its backend gave up.
    Failed { watch: WatchKey },
}

/// Which attempt an answer is for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(crate) struct AttemptRef {
    pub(crate) session: String,
    pub(crate) opened_by: String,
    pub(crate) n: u32,
}

/// One agent's record and episode.
struct Watched {
    tool: Tool,
    session: String,
    agent_dir: PathBuf,
    auto: bool,
    /// Whether anything is decided from the record, or it is read only for
    /// what ends a question.
    obligated: bool,
    /// Resolved once per binding, not on every fold: resolving a Codex
    /// rollout walks its session directories.
    source: Option<(clank_core::agent_config::Session, Option<Source>)>,
    watch: Option<WatchKey>,
    read: Option<Reading>,
    snap: Snapshot,
    episode: Option<Episode>,
    /// A decision of its could not be read or stored, until one stores
    /// what it decides.
    failing: Option<Failing>,
    /// What its last stored decision was made from.
    decided: Option<Inputs>,
    /// What held the gate the last look that asked it, until that cause's
    /// news looks again: no fold carries it.
    held_look: Option<HeldLook>,
    /// Held from the claim of an attempt until its answer is recorded. A
    /// monitor that sees a newer clank installed in between still records
    /// what became of the nudge it sent, so the monitor that follows does
    /// not send it again; and it claims no new one, having no permit to.
    in_flight: Option<crate::upgrade::Permit>,
    /// The last decision found the agent's lock held, so nothing of it was
    /// stored or done: the next fold decides again, and the loop folds
    /// when the lock is released (I9). No deadline retries it.
    awaiting_lock: bool,
    /// Answers that arrived during a hold, or whose decision could not be
    /// stored, applied in order by the next decision that is.
    answers: Vec<(AttemptRef, Answer)>,
    role: String,
    ledger: crate::cli::ledger::Ledger,
    attended: bool,
    blocked_on: Option<String>,
    asking: bool,
    projection: Projection,
    /// When the record was last written, in unix seconds, as of the last
    /// read of it.
    last_activity: Option<u64>,
    /// When the presentation carrying owed work to the agent stops
    /// counting as a delivery, until that moment has been acted on.
    in_flight_until: Option<u64>,
    /// Where the agent stood at its last decision: what that decision
    /// acted on, and what its published case is read from.
    standing: Option<Standing>,
    fallback: Option<Fallback>,
    stall: Option<Stall>,
    /// The activity last published, and since when.
    activity: Option<(crate::cli::agent_state::Activity, u64)>,
    published: Option<crate::cli::agent_state::AgentState>,
    /// Why its last typed attempt found no pane to type into, until one is
    /// submitted or it is bound again.
    no_pane: Option<String>,
    /// The binding it holds: binding again, even to the same session, is a
    /// new binding.
    binding: Option<clank_core::agent_config::Session>,
    /// A verified user command waits for its turn to end, so its record is
    /// read whether or not it owes anything.
    user_command: bool,
    /// How the monitor could reach it, by the connection table it last
    /// told recovery of.
    reach: crate::cli::agent_state::Reachability,
    /// What the Stop its hook reported says of its latest turn, as of the
    /// Stop and the place in the record it was judged at.
    stop_checked: Option<(clank_core::turn_policy::Stopped, (u64, u64), Option<Stop>)>,
    /// When its published evidence of working is next renewed or runs out.
    working_look: Option<u64>,
}

/// What held a look of the gate, by the news that can end it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldLook {
    /// The monitor's live custody of its turns: a presentation, a report,
    /// an attendance. Its news is the agent's next projection.
    Custody,
    /// A log another process held. Its news is that lock's release.
    Lock,
}

/// A decision that could not be read or stored, and what can end that.
#[derive(Debug)]
struct Failing {
    /// What its decisions wait on: none is made before it moves. `None`
    /// once it has and a decision since stored nothing, which proves
    /// nothing of what failed.
    cause: Option<Cause>,
    why: String,
    /// Set by the first failure of the run and never put off: neither
    /// later failures nor anything else moving reach it.
    report_by: u64,
    reported: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Cause {
    /// The agent's state could not be read or written. Tried again once it
    /// is no longer as the failure left it.
    State(Evidence),
    /// A different clank is installed. Tried again once the installation
    /// moves: `heard` once it has.
    Stale { heard: bool },
}

impl Failing {
    fn held(&self) -> bool {
        self.cause.is_some()
    }

    fn moved(&self, agent_dir: &Path) -> bool {
        match &self.cause {
            None => true,
            Some(Cause::State(left)) => *left != Evidence::of(agent_dir),
            Some(Cause::Stale { heard }) => *heard,
        }
    }

    /// Say so once its deadline has come.
    fn report(&mut self, author: &clank_core::ids::AgentLabel, now: u64) {
        if self.reported || self.report_by > now {
            return;
        }
        self.reported = true;
        eprintln!(
            "monitor: `{author}`'s recovery has gone unrecorded past its deadline ({}); it is \
             tried again only once that changes",
            self.why
        );
    }

    /// What status says of it once reported.
    fn notice(&self) -> Option<String> {
        (self.reported && self.held())
            .then(|| format!("its recovery could not be recorded: {}", self.why))
    }
}

/// The agent's state as a failed read or write left it: `state.json` by
/// kind, permissions, size and modification time, and its directory by
/// kind and permissions alone, since a failed write's staging comes and
/// goes in it.
#[derive(Debug, PartialEq, Eq)]
struct Evidence(Vec<Result<Stat, std::io::ErrorKind>>);

/// A file's kind, permissions, size and modification time.
type Stat = (bool, u32, u64, Option<std::time::SystemTime>);

impl Evidence {
    fn of(agent_dir: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let stat = |path: &Path| {
            std::fs::symlink_metadata(path)
                .map(|m| {
                    let file = !m.is_dir();
                    (
                        m.is_dir(),
                        m.permissions().mode(),
                        if file { m.len() } else { 0 },
                        m.modified().ok().filter(|_| file),
                    )
                })
                .map_err(|e| e.kind())
        };
        Evidence(vec![stat(agent_dir), stat(&doc::path(agent_dir))])
    }
}

/// What a decision about an agent is made from besides its episode and
/// the clock.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Inputs {
    snap: Snapshot,
    readable: bool,
    capped: bool,
    hold: Option<crate::cli::agent_state::HandsOff>,
    in_flight_until: Option<u64>,
    obligated: bool,
    no_waiter: bool,
    fallback: Option<Fallback>,
    stall: Option<Stall>,
    role: String,
    bound: Option<Bound>,
    period: Option<String>,
    quiet_since: Option<u64>,
    projection: Projection,
}

impl Inputs {
    fn of(w: &Watched) -> Self {
        Inputs {
            snap: w.snap.clone(),
            readable: legible(w),
            capped: capped(w),
            hold: hold(w),
            in_flight_until: w.in_flight_until,
            obligated: w.obligated,
            no_waiter: no_waiter(w),
            fallback: w.fallback.clone(),
            stall: w.stall,
            role: w.role.clone(),
            bound: w.binding.as_ref().map(Bound::of),
            period: period(w),
            quiet_since: quiet_since(w),
            projection: w.projection.clone(),
        }
    }
}

struct Reading {
    path: PathBuf,
    tail: crate::cli::web::transcript::Tail,
    reader: RecordReader,
}

/// Every agent's recovery, as the monitor's loop drives it.
///
/// A record is armed only while something is decided or shown from it
/// ([`reads`]). It is read once when armed, then only when its watch
/// reports a change, and once more before a deadline decides.
pub(crate) struct Driver {
    agents: std::collections::BTreeMap<clank_core::ids::AgentLabel, Watched>,
    /// The watches the watcher holds. The driver is their one owner, and
    /// agents sharing a directory share one watch.
    installed: std::collections::BTreeSet<WatchKey>,
    /// Watches lost since the last fold, installed again only by the next
    /// one: a backend that keeps failing must not be retried in a loop.
    lost: std::collections::BTreeSet<WatchKey>,
    cwd: PathBuf,
    home: PathBuf,
    /// Each dispatched attempt not yet settled in its agent's nudge
    /// history, and where that agent keeps its pending file. Captured at
    /// dispatch and saved beside the agent, so it outlives the episode, the
    /// agent's place on the roster, and the monitor itself.
    pending:
        std::collections::BTreeMap<(clank_core::ids::AgentLabel, AttemptRef), (PathBuf, Pending)>,
    /// This monitor, as each published state names it.
    observer: crate::cli::agent_state::Observer,
    /// The monitor's connection table as last told. `None` until it is:
    /// then nothing is known of anyone's reachability.
    waiters: Option<Waiters>,
    /// The bound agents the last fold could not read: nothing has been
    /// decided for them since.
    unknown: std::collections::BTreeSet<clank_core::ids::AgentLabel>,
}

/// What an attempt's history record needs, as it was when dispatched, and
/// when it is settled as unanswered if nothing answers first.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Pending {
    pub(crate) attempt: AttemptRef,
    pub(crate) at: u64,
    pub(crate) class: String,
    #[serde(default)]
    pub(crate) kind: Kind,
    /// Its place in its own episode's budget: one for the first attempt
    /// after any reset, whatever its number.
    #[serde(default)]
    pub(crate) ordinal: u32,
    /// [`Transport::name`].
    pub(crate) transport: String,
    pub(crate) text: String,
    pub(crate) due: u64,
}

impl Pending {
    fn record(
        &self,
        at: u64,
        outcome: crate::cli::nudge_log::Outcome,
    ) -> crate::cli::nudge_log::Record {
        crate::cli::nudge_log::Record {
            at,
            attempt: format!(
                "recovery:{}:{}:{}",
                self.attempt.session, self.attempt.opened_by, self.attempt.n
            ),
            trigger: match (self.kind, self.class.as_str()) {
                (Kind::Fallback, _) => crate::cli::nudge_log::Trigger::Fallback {
                    attempt: self.place(),
                },
                (_, STALL) => crate::cli::nudge_log::Trigger::Stall,
                (_, IDLE) => crate::cli::nudge_log::Trigger::Idle {
                    attempt: self.place(),
                    of: IDLE_WAITS.len() as u32,
                },
                (_, class) => crate::cli::nudge_log::Trigger::Retry {
                    class: class.to_string(),
                    attempt: self.place(),
                    of: retries(class).len() as u32,
                },
            },
            text: self.text.clone(),
            outcome,
        }
    }

    /// Its place in its budget, for a pending attempt saved before places
    /// were: its number, which was its place until a reset.
    fn place(&self) -> u32 {
        match self.ordinal {
            0 => self.attempt.n,
            n => n,
        }
    }

    /// What `answer` lets the history claim. A helper's `Submitted` is its
    /// report before the exit that wakes the harness; only Codex's
    /// `turn/start` answers for the transport itself.
    fn outcome(&self, answer: &Answer) -> crate::cli::nudge_log::Outcome {
        use crate::cli::nudge_log::Outcome;
        match answer {
            Answer::Submitted { .. } if self.transport == Transport::Helper.name() => {
                Outcome::Reported
            }
            Answer::Submitted { .. } => Outcome::Submitted,
            Answer::Refused => Outcome::Refused {
                reason: "the agent was no longer idle at the failed turn".into(),
            },
            Answer::Unavailable => Outcome::Refused {
                reason: Transport::named(&self.transport).map_or_else(
                    || format!("no {} was there to try", self.transport),
                    Transport::absent,
                ),
            },
            Answer::NoPane(why) => Outcome::Refused {
                reason: why.clone(),
            },
            Answer::Unsent(why) => Outcome::Refused {
                reason: why.why().into(),
            },
            Answer::Indeterminate => Outcome::Indeterminate {
                reason: "it may have reached the harness".into(),
            },
        }
    }
}

fn pending_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("nudge-pending.json")
}

fn load_pending(agent_dir: &Path) -> Vec<Pending> {
    std::fs::read(pending_path(agent_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

impl Driver {
    pub(crate) fn new(cwd: PathBuf, home: PathBuf) -> Self {
        Self {
            agents: Default::default(),
            installed: Default::default(),
            lost: Default::default(),
            unknown: Default::default(),
            cwd,
            home,
            pending: Default::default(),
            observer: crate::cli::agent_state::Observer::me(),
            waiters: None,
        }
    }

    /// The monitor's connection table changed, or may have: each agent's
    /// reachability is what it says now, and an agent with no waiter has
    /// its record read whether or not it is owed anything, since only the
    /// record says whether it is waiting or working. The watches to
    /// install and release.
    pub(crate) fn reach(&mut self, waiters: Waiters, now: u64) -> Vec<Act> {
        if self.waiters.as_ref() == Some(&waiters) {
            return Vec::new();
        }
        for (author, w) in self.agents.iter_mut() {
            reached(author, w, &waiters, now);
            match (reads(w), w.binding.clone()) {
                (true, Some(binding)) => {
                    watch_record(w, &binding, &self.cwd, &self.home);
                }
                (false, _) => disarm(w),
                _ => {}
            }
        }
        self.waiters = Some(waiters);
        for w in self.agents.values_mut() {
            owe_a_look_if_moved(w, false);
        }
        let acts = self.sync_watches();
        self.publish(now);
        acts
    }

    /// Locks the loop found held were released, and `observed` is the fold
    /// after: a look of the gate one of them held is owed again, though
    /// nothing else the agent is decided from moved.
    pub(crate) fn released(&mut self, observed: impl Into<Observed>, now: u64) -> Vec<Act> {
        for w in self.agents.values_mut() {
            if w.held_look.take_if(|h| *h == HeldLook::Lock).is_some() {
                owe_a_look_if_moved(w, true);
            }
        }
        self.reconcile(observed, now)
    }

    /// The installation moved: what a stale build could not store is
    /// decided again.
    pub(crate) fn installed(&mut self, now: u64) -> Vec<Act> {
        let mut acts = Vec::new();
        for (author, w) in self.agents.iter_mut() {
            if let Some(Failing {
                cause: Some(Cause::Stale { heard }),
                ..
            }) = &mut w.failing
            {
                *heard = true;
                acts.extend(decision(author, w, now, None, None));
            }
        }
        self.publish(now);
        self.accounted(acts, now)
    }

    /// Remember each dispatch in `acts` as pending history.
    fn accounted(&mut self, acts: Vec<Act>, now: u64) -> Vec<Act> {
        for act in &acts {
            let Act::Dispatch {
                author,
                attempt,
                transport,
                text,
                ..
            } = act
            else {
                continue;
            };
            let Some(w) = self.agents.get(author) else {
                continue;
            };
            let (class, kind, ordinal) = w
                .episode
                .as_ref()
                .filter(|e| e.opened_by == attempt.opened_by)
                .map(|e| {
                    // A fallback sends at most once; its place is its check.
                    let place = match e.kind {
                        Kind::Fallback => e.attempts.len(),
                        _ => e.spent(),
                    };
                    (e.class.clone(), e.kind, place as u32)
                })
                .unwrap_or_default();
            let pending = Pending {
                attempt: attempt.clone(),
                at: now,
                class,
                kind,
                ordinal,
                transport: transport.name().into(),
                text: text.clone(),
                due: now + ANSWER_WITHIN,
            };
            self.pending.insert(
                (author.clone(), attempt.clone()),
                (w.agent_dir.clone(), pending),
            );
            self.save_pending(author);
        }
        acts
    }

    /// Settle `attempt`'s history with `outcome`, once: whatever the episode
    /// has since become, and whether or not recovery still acts on it. The
    /// row is appended before the attempt stops being pending, so a stop
    /// between the two leaves it to settle again, and the journal keeps
    /// one row per attempt. A failed append loses the row, never a retry.
    fn settle(
        &mut self,
        author: &clank_core::ids::AgentLabel,
        attempt: &AttemptRef,
        outcome: impl FnOnce(&Pending) -> crate::cli::nudge_log::Outcome,
        now: u64,
    ) {
        self.settle_with(author, attempt, outcome, now, |dir, record| {
            if let Err(e) = crate::cli::nudge_log::append(dir, record) {
                eprintln!("monitor: could not record `{author}`'s nudge: {e}");
            }
        });
    }

    /// [`Self::settle`] with the append supplied.
    fn settle_with(
        &mut self,
        author: &clank_core::ids::AgentLabel,
        attempt: &AttemptRef,
        outcome: impl FnOnce(&Pending) -> crate::cli::nudge_log::Outcome,
        now: u64,
        append: impl FnOnce(&Path, &crate::cli::nudge_log::Record),
    ) {
        let key = (author.clone(), attempt.clone());
        let Some((dir, pending)) = self.pending.get(&key) else {
            return;
        };
        append(dir, &pending.record(now, outcome(pending)));
        let (dir, _) = self.pending.remove(&key).expect("present");
        self.save_pending_in(author, &dir);
    }

    /// Every attempt saved as pending in the repo's agent directories,
    /// found once when the monitor starts: an attempt outlives its agent's
    /// place on the roster as well as the monitor that sent it.
    pub(crate) fn discover_pending(&mut self, agents_root: &Path) {
        let Ok(entries) = std::fs::read_dir(agents_root) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(author) =
                clank_core::ids::AgentLabel::parse(&entry.file_name().to_string_lossy())
            else {
                continue;
            };
            let dir = entry.path();
            for p in load_pending(&dir) {
                self.pending
                    .entry((author.clone(), p.attempt.clone()))
                    .or_insert((dir.clone(), p));
            }
        }
    }

    fn save_pending(&self, author: &clank_core::ids::AgentLabel) {
        if let Some(w) = self.agents.get(author) {
            self.save_pending_in(author, &w.agent_dir);
        }
    }

    /// Write `author`'s pending attempts into `dir`, or remove the file when
    /// none is left. Best effort: a lost file loses history, never a retry.
    fn save_pending_in(&self, author: &clank_core::ids::AgentLabel, dir: &Path) {
        let Ok(_permit) = crate::upgrade::writing() else {
            return;
        };
        let mine: Vec<&Pending> = self
            .pending
            .iter()
            .filter(|((a, _), _)| a == author)
            .map(|(_, (_, p))| p)
            .collect();
        let path = pending_path(dir);
        if mine.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        if let Ok(bytes) = serde_json::to_vec(&mine) {
            let tmp = path.with_extension("json.tmp");
            let _ = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, &path));
        }
    }

    /// Settle every pending attempt whose answer never came by its deadline,
    /// whatever has become of its agent's recovery or roster place.
    fn settle_expired(&mut self, now: u64) {
        let expired: Vec<(clank_core::ids::AgentLabel, AttemptRef)> = self
            .pending
            .iter()
            .filter(|(_, (_, p))| p.due <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for (author, attempt) in expired {
            self.settle(
                &author,
                &attempt,
                |_| crate::cli::nudge_log::Outcome::Indeterminate {
                    reason: "no answer came".into(),
                },
                now,
            );
        }
    }

    /// The soonest moment the loop must call [`Driver::due`].
    pub(crate) fn next_due(&self) -> Option<u64> {
        self.agents
            .values()
            .flat_map(next_look)
            .chain(self.pending.values().map(|(_, p)| p.due))
            .min()
    }

    /// The soonest moment published evidence that an agent is working
    /// must be looked at again, by [`Driver::due`]: to renew it from the
    /// record, or to stop saying it.
    pub(crate) fn evidence_due(&self) -> Option<u64> {
        self.agents.values().filter_map(|w| w.working_look).min()
    }

    /// Whether the latest fold left some bound agent unknown, or some
    /// decision found its agent's lock held: either waits for a fold after
    /// the held lock's release.
    pub(crate) fn awaits_a_complete_fold(&self) -> bool {
        !self.unknown.is_empty() || self.agents.values().any(|w| w.awaiting_lock)
    }

    /// Bring every agent in line with the latest fold.
    pub(crate) fn reconcile(&mut self, observed: impl Into<Observed>, now: u64) -> Vec<Act> {
        let Observed { facts, unknown } = observed.into();
        let mut acts = Vec::new();
        let present: Vec<_> = facts
            .iter()
            .map(|f| f.author.clone())
            .chain(unknown.iter().cloned())
            .collect();
        self.unknown = unknown;
        let gone: Vec<_> = self
            .agents
            .keys()
            .filter(|a| !present.contains(a))
            .cloned()
            .collect();
        for author in gone {
            self.agents.remove(&author);
        }
        for f in facts {
            if !self.agents.contains_key(&f.author) {
                for p in load_pending(&f.agent_dir) {
                    self.pending
                        .entry((f.author.clone(), p.attempt.clone()))
                        .or_insert((f.agent_dir.clone(), p));
                }
            }
            let session = f.session.id.as_str().to_string();
            let w = self
                .agents
                .entry(f.author.clone())
                .or_insert_with(|| Watched {
                    tool: f.session.tool,
                    session: session.clone(),
                    agent_dir: f.agent_dir.clone(),
                    auto: f.auto,
                    obligated: !f.ledger.owed().is_empty(),
                    source: None,
                    watch: None,
                    read: None,
                    snap: Snapshot::default(),
                    episode: load(&f.agent_dir),
                    failing: None,
                    decided: None,
                    held_look: None,
                    in_flight: None,
                    awaiting_lock: false,
                    answers: Vec::new(),
                    role: String::new(),
                    ledger: Default::default(),
                    attended: false,
                    blocked_on: None,
                    asking: false,
                    projection: Default::default(),
                    last_activity: None,
                    in_flight_until: None,
                    standing: None,
                    fallback: None,
                    stall: None,
                    activity: None,
                    published: crate::cli::agent_state::load(&f.agent_dir),
                    no_pane: None,
                    binding: None,
                    user_command: false,
                    reach: Default::default(),
                    stop_checked: None,
                    working_look: None,
                });
            w.auto = f.auto;
            w.obligated = !f.ledger.owed().is_empty();
            w.in_flight_until = f.ledger.in_flight_until(now);
            w.ledger = f.ledger.clone();
            w.role = f.role.clone();
            if w.binding.as_ref() != Some(&f.session) {
                w.binding = Some(f.session.clone());
                w.no_pane = None;
            }
            w.attended = f.attended;
            w.blocked_on = f.blocked_on.clone();
            w.asking = f.asking;
            w.projection = f.projection.clone();
            stopped(w);
            w.fallback = f.blind_nudge.map(|every| Fallback {
                identity: fallback_identity(&f.work),
                every,
            });
            w.stall = f.stall;
            if w.session != session {
                acts.extend(decision(
                    &f.author,
                    w,
                    now,
                    Some(Gate::SessionChanged),
                    None,
                ));
                disarm(w);
                w.session = session;
                w.tool = f.session.tool;
                w.snap = Snapshot::default();
                w.activity = None;
                w.published = None;
                w.reach = Default::default();
            }
            if let Some(waiters) = &self.waiters {
                reached(&f.author, w, waiters, now);
            }
            if !w.obligated {
                acts.extend(decision(
                    &f.author,
                    w,
                    now,
                    Some(Gate::ObligationCleared),
                    None,
                ));
                if reads(w) {
                    watch_record(w, &f.session, &self.cwd, &self.home);
                } else {
                    disarm(w);
                }
                continue;
            }
            watch_record(w, &f.session, &self.cwd, &self.home);
            // Decided on every fold: only a fold says whether the agent is
            // still eligible, so only a fold can take away, or give back,
            // its permission to be sent anything.
            acts.extend(decision(&f.author, w, now, None, None));
        }
        self.lost.clear();
        acts.extend(self.sync_watches());
        self.publish(now);
        self.accounted(acts, now)
    }

    /// Read the records of exactly `wanted`'s agents whether or not they owe
    /// anything, for the user commands waiting on their turns: the watches
    /// to install and release.
    pub(crate) fn want_records(
        &mut self,
        wanted: &std::collections::BTreeSet<clank_core::ids::AgentLabel>,
    ) -> Vec<Act> {
        for (author, w) in self.agents.iter_mut() {
            let want = wanted.contains(author);
            if want == w.user_command {
                continue;
            }
            w.user_command = want;
            match (want, w.binding.clone()) {
                (true, Some(binding)) => {
                    watch_record(w, &binding, &self.cwd, &self.home);
                }
                (false, _) if !reads(w) => disarm(w),
                _ => {}
            }
        }
        self.sync_watches()
    }

    /// Whether `author`'s record, read afresh, shows `session`'s latest
    /// turn completed, or why not.
    pub(crate) fn turn_completed(
        &mut self,
        author: &clank_core::ids::AgentLabel,
        session: &str,
    ) -> Result<(), String> {
        use crate::cli::agent_state::Activity;
        let w = self
            .agents
            .get_mut(author)
            .ok_or("the monitor does not follow it yet")?;
        if w.session != session {
            return Err("the monitor follows another of its sessions".into());
        }
        read_afresh(w, &self.cwd, &self.home);
        match activity(w, unix_now()) {
            Activity::Idle => Ok(()),
            Activity::Working(_) | Activity::TurnOpen => Err("its turn is running".into()),
            Activity::Asking => Err("a question to the user is pending".into()),
            Activity::Failed(class) => Err(format!("its latest turn failed ({class})")),
            Activity::Interrupted => Err("its latest turn was interrupted".into()),
            Activity::Unknown(why) => Err(why),
            Activity::Unobserved => Err("its record is not being read yet".into()),
        }
    }

    /// Install the watches agents need and release the rest. One watch per
    /// directory however many agents need it, so a release can never leave
    /// another agent unwatched.
    fn sync_watches(&mut self) -> Vec<Act> {
        let wanted: std::collections::BTreeSet<WatchKey> = self
            .agents
            .values()
            .filter_map(|w| w.watch.clone())
            .filter(|watch| !self.lost.contains(watch))
            .collect();
        let mut acts: Vec<Act> = self
            .installed
            .difference(&wanted)
            .cloned()
            .map(Act::Unwatch)
            .collect();
        acts.extend(wanted.difference(&self.installed).cloned().map(Act::Watch));
        self.installed = wanted;
        acts
    }

    /// Something changed under a watch: whichever records it covers are
    /// found, armed or read, and decided on.
    pub(crate) fn changed(&mut self, event: RecordEvent, now: u64) -> Vec<Act> {
        let mut acts = Vec::new();
        match &event {
            RecordEvent::Failed { watch } => {
                // The watcher has let it go; the next fold installs it again.
                eprintln!(
                    "monitor: recovery lost its watch on {}",
                    watch.dir.display()
                );
                self.installed.remove(watch);
                self.lost.insert(watch.clone());
            }
            RecordEvent::Changed { watch, path } => {
                for (author, w) in self.agents.iter_mut() {
                    if w.watch.as_ref() != Some(watch) {
                        continue;
                    }
                    if let Some((session, Some(source))) = &mut w.source {
                        if let Some(found) = source.found(path, session.id.as_str()) {
                            *source = Source::At(found);
                        } else if path == &watch.dir
                            && let Source::Find { .. } = source
                            && let Some(again) =
                                record_source(&w.agent_dir, session, &self.cwd, &self.home)
                        {
                            // The watch is now in place: a rollout written
                            // before it was, and quiet since, is found once
                            // here, never again by scanning.
                            *source = again;
                        }
                    }
                    let was = w.read.is_some();
                    let armed = ensure(w);
                    let lost = !armed && !refresh(w) && was && w.read.is_none();
                    if (armed || lost || w.read.is_some()) && w.obligated {
                        acts.extend(decision(author, w, now, None, None));
                    }
                }
            }
        }
        acts.extend(self.sync_watches());
        self.publish(now);
        self.accounted(acts, now)
    }

    /// Fire every deadline that has passed, after reading the record and
    /// asking `gate` about the agent as it is now.
    pub(crate) fn due(
        &mut self,
        now: u64,
        mut gate: impl FnMut(&clank_core::ids::AgentLabel, &str) -> Gate,
    ) -> Vec<Act> {
        let mut acts = Vec::new();
        self.settle_expired(now);
        for (author, w) in self.agents.iter_mut() {
            if let Some(failing) = w.failing.as_mut().filter(|f| f.held()) {
                failing.report(author, now);
                continue;
            }
            // A delivery that ran out of time is looked at as a deadline is:
            // nothing else marks the moment it stopped being one.
            let due = w
                .episode
                .as_ref()
                .filter(|e| e.live())
                .is_some_and(|e| e.wait.passed(now))
                || w.in_flight_until.take_if(|at| *at <= now).is_some();
            if !due || w.awaiting_lock {
                continue;
            }
            let fresh = refresh(w);
            let mut g = gate(author, &w.session);
            if g == Gate::AutoOff {
                w.auto = false;
            }
            if g == Gate::Go && !fresh {
                g = Gate::Unobserved;
            }
            // A decision owed across a hold is made from the agent as the
            // folds since have left it, not only as the gate sees it now.
            if !w.obligated {
                g = Gate::ObligationCleared;
            }
            acts.extend(decision(author, w, now, Some(g), None));
        }
        self.publish(now);
        self.accounted(acts, now)
    }

    /// A transport's answer, applied only to the attempt it was for.
    pub(crate) fn answer(
        &mut self,
        author: &clank_core::ids::AgentLabel,
        attempt: &AttemptRef,
        answer: Answer,
        now: u64,
    ) -> Vec<Act> {
        self.settle(author, attempt, |p| p.outcome(&answer), now);
        let mut acts = Vec::new();
        if let Some(w) = self.agents.get_mut(author) {
            if attempt.session == w.session {
                match &answer {
                    Answer::NoPane(why) => w.no_pane = Some(why.clone()),
                    Answer::Submitted { .. } => w.no_pane = None,
                    _ => {}
                }
            }
            acts.extend(decision(author, w, now, None, Some((attempt, answer))));
        }
        self.publish(now);
        self.accounted(acts, now)
    }

    /// Whether `attempt` may still be sent to `author` now: still this
    /// agent's claimed attempt, on its binding and unsuppressed; the role
    /// and work derived `live`, from disk at the send, still the ones it was
    /// claimed under; and, the record read afresh, its target still the
    /// latest, ended turn. A fallback's record must still be unreadable,
    /// and its live work still the interval's.
    pub(crate) fn may_send(
        &mut self,
        author: &clank_core::ids::AgentLabel,
        attempt: &AttemptRef,
        live: &Live,
    ) -> Result<(), Unsent> {
        let Some(w) = self.agents.get_mut(author) else {
            return Err(Unsent::NotCurrent);
        };
        let Some(e) = w.episode.clone() else {
            return Err(Unsent::NotCurrent);
        };
        let claimed = e.session == attempt.session
            && e.opened_by == attempt.opened_by
            && e.state == State::Dispatched
            && e.attempts
                .last()
                .is_some_and(|a| a.n == attempt.n && a.disposition == Disposition::Claimed);
        if !claimed
            || w.session != attempt.session
            || !w.obligated
            || !matches!(w.standing, Some(Standing::Recover(_)))
            || live.role != e.role
            || w.role != e.role
            || e.bound.as_ref().is_some_and(|b| {
                w.binding.as_ref().map(Bound::of).as_ref() != Some(b)
                    || live.bound.as_ref() != Some(b)
            })
            || live.work.is_empty()
        {
            return Err(Unsent::NotCurrent);
        }
        let current = match e.kind {
            Kind::Fallback => {
                !legible(w) && w.fallback.is_some() && fallback_identity(&live.work) == e.opened_by
            }
            _ => {
                refresh(w)
                    && stands(&e, &w.snap)
                    && (e.kind != Kind::Stall || period(w).as_ref() == Some(&e.opened_by))
            }
        };
        if !current {
            return Err(Unsent::NotCurrent);
        }
        still_permitted(w, &e, live)
    }

    /// Publish `author`'s turn projection as it is now.
    pub(crate) fn project(
        &mut self,
        author: &clank_core::ids::AgentLabel,
        projection: Projection,
        now: u64,
    ) {
        if let Some(w) = self.agents.get_mut(author) {
            w.projection = projection;
            stopped(w);
            let custody = w.held_look.take_if(|h| *h == HeldLook::Custody).is_some();
            owe_a_look_if_moved(w, custody);
            self.publish(now);
        }
    }

    /// Publish each agent's state that changed in meaning.
    fn publish(&mut self, now: u64) {
        use crate::cli::agent_state::{Activity, Reachability};
        for w in self.agents.values_mut() {
            let held = w.published.as_ref();
            let activity = evidenced(activity(w, now), held, now);
            w.working_look = working_look(&activity, now);
            // A monitor that takes over an agent takes over its clock: the
            // activity it finds published has lasted since it was.
            let since = match (&w.activity, &w.published) {
                (Some((a, since)), _) if continues(a, &activity) => *since,
                (None, Some(p)) if continues(&p.activity, &activity) => p.since,
                _ => now,
            };
            // A turn this monitor saw end with no waiter connected dates
            // itself: whenever the last waiter went, the agent has waited
            // without one from here.
            let was_open = matches!(
                w.activity,
                Some((Activity::Working(_) | Activity::TurnOpen, _))
            );
            if let (true, Activity::Idle, Reachability::NoWaiter { since: None }) =
                (was_open, &activity, &w.reach)
            {
                w.reach = Reachability::NoWaiter { since: Some(now) };
            }
            w.activity = Some((activity.clone(), since));
            let state = crate::cli::agent_state::AgentState {
                monitor: self.observer.clone(),
                activity,
                since,
                reachability: w.reach.clone(),
                owed: owing(w),
                nudge: nudge(w.episode.as_ref()),
                cannot_resume: match transport_for(w.tool) {
                    Ok(_) => w.no_pane.clone(),
                    Err(why) => Some(why.to_string()),
                },
                attending: w.projection.attended.clone(),
                asking: w.projection.asking.clone(),
                repeated: w.projection.repeated,
            };
            // A state left unpublished, by a stale monitor or a held lock,
            // stays owed to `published`: the monitor that follows writes
            // it, and so does the next publish after the lock's release.
            if w.published.as_ref() != Some(&state)
                && let Ok(permit) = crate::upgrade::process().permit()
                && let Ok(session) = clank_core::SessionId::parse(&w.session)
                && crate::cli::agent_state::store(&w.agent_dir, &session, &state, &permit)
            {
                w.published = Some(state);
            }
        }
    }

    /// A helper's answer to one of `author`'s attempts, whether or not
    /// `author` is still on the roster: its attempt's report.
    pub(crate) fn answered(
        &mut self,
        author: &clank_core::ids::AgentLabel,
        reply: Reply,
        now: u64,
    ) -> Vec<Act> {
        let attempt = reply.attempt();
        let answer = reply.answer();
        let acts = match self.agents.get_mut(author) {
            Some(w) => decision(author, w, now, None, Some((&attempt, answer.clone()))),
            None => Vec::new(),
        };
        self.settle(author, &attempt, |p| p.outcome(&answer), now);
        self.publish(now);
        self.accounted(acts, now)
    }
}

/// Keep the agent's watch on where its record lives, and its reading on
/// the record that is there now. Whether a record was newly read.
/// Keep `w`'s record read and watched; whether it was (re)armed. The
/// watch reports what changes: nothing is looked at again on a fold.
fn watch_record(
    w: &mut Watched,
    session: &clank_core::agent_config::Session,
    cwd: &Path,
    home: &Path,
) -> bool {
    let rebound = w.source.as_ref().is_none_or(|(s, _)| s != session);
    if rebound {
        // A new binding, or a new record for the same session.
        let source = record_source(&w.agent_dir, session, cwd, home);
        w.source = Some((session.clone(), source));
    }
    (rebound || w.watch.is_none()) && ensure(w)
}

fn ensure(w: &mut Watched) -> bool {
    let Some((_, Some(source))) = &w.source else {
        disarm(w);
        return false;
    };
    w.watch = Some(source.watch());
    let Source::At(path) = source else {
        return false;
    };
    if w.read.as_ref().is_some_and(|r| &r.path == path) {
        return false;
    }
    let path = path.clone();
    w.read = None;
    w.snap = Snapshot::default();
    arm(w, path)
}

fn arm(w: &mut Watched, path: PathBuf) -> bool {
    let Ok((tail, reader, snap)) = bootstrap(&path, w.tool, &w.session) else {
        return false;
    };
    // A record whose last write cannot be dated cannot time a silence:
    // it is not read, and the agent is recovered as one that is not.
    let Some(written) = written(&path) else {
        return false;
    };
    w.last_activity = Some(written);
    w.read = Some(Reading { path, tail, reader });
    w.snap = snap;
    stopped(w);
    let seen = w.snap.ids().map(str::to_string).collect();
    question_evidence(w, seen, Vec::new(), true);
    true
}

/// What a Claude agent's record says about the questions it asked: the
/// turns `seen` begin, in the record's order, are behind the newest; the
/// calls it `returned` are over; and a failed newest turn ends that turn's
/// questions (a provider error skips Stop). Attributed by the record's own
/// order and keys, never by the failure, which names no turn. On `arming`,
/// each question still pending is looked for in the record itself, once.
fn question_evidence(
    w: &Watched,
    seen: Vec<String>,
    returned: Vec<super::question_state::Key>,
    arming: bool,
) {
    use super::question_state::{Observation, load, observe, recorded_end};
    if w.tool != Tool::Claude {
        return;
    }
    let pending: Vec<super::question_state::Key> = load(&w.agent_dir, &w.session)
        .map(|s| s.pending.into_iter().map(|q| q.key).collect())
        .unwrap_or_default();
    // Only a pending call's result is news: a hook ran before the record
    // published any call, so every other one is already recorded.
    let mut evidence: Vec<Observation> = returned
        .into_iter()
        .filter(|k| pending.contains(k))
        .map(|key| Observation::Result { key })
        .collect();
    if let Some(latest) = w.snap.latest() {
        evidence.push(Observation::Behind {
            session: w.session.clone(),
            older: seen.into_iter().filter(|id| *id != latest.id).collect(),
        });
        if matches!(latest.outcome, Outcome::Failed(_)) {
            evidence.push(Observation::TurnOver {
                session: w.session.clone(),
                prompt: latest.id.clone(),
            });
        }
    }
    if let (true, Some(read)) = (arming, &w.read) {
        evidence.extend(
            pending
                .iter()
                .filter(|k| k.session == w.session)
                .filter_map(|k| recorded_end(&read.path, k)),
        );
    }
    observe(&w.agent_dir, evidence);
}

fn read_afresh(w: &mut Watched, cwd: &Path, home: &Path) {
    if w.read.is_none() {
        if let Some(binding) = w.binding.clone() {
            watch_record(w, &binding, cwd, home);
        }
    } else {
        refresh(w);
    }
}

/// Bring the snapshot in line with the one thing besides the record's own
/// word that says a turn is over: the Stop its hook reported.
fn stopped(w: &mut Watched) {
    let said = stop_reported(w);
    w.snap.set_stop(said);
}

/// What the Stop `w`'s hook reported says of its latest turn, read again
/// only when the Stop or the record has moved.
///
/// Only what the hook itself saw of the record ends a turn. A placed Stop
/// speaks for its turn by name while the place the hook read is still
/// that turn's newest boundary. A Stop with no place speaks for the
/// latest turn only while the record is exactly the file and length the
/// hook had in front of it: anything written since, before the monitor
/// was told or after, may be the agent going again.
///
/// Where the Stop ends nothing, it says nothing of a turn it did not
/// name, or, naming none, of a record written after the monitor was
/// told; otherwise the latest turn cannot be placed, and is neither
/// running nor over.
fn stop_reported(w: &mut Watched) -> Option<Stop> {
    let (Some(stop), Some(r)) = (w.projection.stopped.clone(), w.read.as_ref()) else {
        w.stop_checked = None;
        return None;
    };
    let at = r.tail.at();
    if let Some((_, _, said)) = w
        .stop_checked
        .as_ref()
        .filter(|(checked, read, _)| *checked == stop && *read == at)
    {
        return *said;
    }
    let latest = w.snap.latest().filter(|_| w.snap.anchored());
    let named = stop.turn.as_deref();
    let said = match (latest, stop.position) {
        (None, _) => None,
        (Some(t), _) if named.is_some_and(|turn| turn != t.id) => None,
        (Some(_), Some(position)) => named
            .and_then(|turn| match w.tool {
                Tool::Claude => crate::cli::wake_repeat::claude_boundary(&r.path),
                Tool::Codex => crate::cli::wake_repeat::codex_boundary(&r.path, turn),
                Tool::Grok | Tool::OpenCode | Tool::Agy => None,
            })
            .is_some_and(|b| Some(b.turn.as_str()) == named && b.position == position)
            .then_some(Stop::Reported),
        (Some(_), None) if stop.read_to.is_some_and(|seen| (seen.file, seen.len) == at) => {
            Some(Stop::Reported)
        }
        (Some(_), None) => match (named, written_ms(&r.path)) {
            (None, Some(written)) if written > stop.at => None,
            _ => Some(Stop::Unplaced),
        },
    };
    w.stop_checked = Some((stop, at, said));
    said
}

/// When the record at `path` was last written, in unix milliseconds. Set
/// against the moment the monitor was told of a Stop it can only show
/// that the record moved after it, never that it did not.
fn written_ms(path: &Path) -> Option<u64> {
    let at = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    Some(at.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64)
}

/// Whether `w`'s record is read: it is owed work, it asked a question or
/// a person's command waits on its turn, or no waiter is connected, when
/// only the record says whether it is waiting or working.
fn reads(w: &Watched) -> bool {
    use crate::cli::agent_state::Reachability;
    w.obligated || w.asking || w.user_command || matches!(w.reach, Reachability::NoWaiter { .. })
}

/// Bring `w`'s reachability in line with the monitor's connection table:
/// the oldest deliverer connected for the tool and session it is bound
/// to, or none once a missing connection means that. A connection of a
/// binding since replaced holds another session, and is nobody's waiter. The moment its last waiter went is when this
/// was seen, else when custody recorded its park lost; otherwise undated.
fn reached(author: &clank_core::ids::AgentLabel, w: &mut Watched, waiters: &Waiters, now: u64) {
    use crate::cli::agent_state::Reachability;
    let connected = waiters
        .connected
        .get(author)
        .into_iter()
        .flatten()
        .find(|waiter| waiter.tool == w.tool && waiter.session == w.session);
    let park_lost = w.projection.unwatched.map(|u| u.since / 1000);
    w.reach = match (connected, &w.reach) {
        (Some(waiter), _) => Reachability::Waiter {
            since: waiter.since,
            build: waiter.build.clone(),
        },
        (None, Reachability::Waiter { .. }) => Reachability::NoWaiter { since: Some(now) },
        (None, Reachability::NoWaiter { since }) => Reachability::NoWaiter {
            since: since.or(park_lost),
        },
        (None, Reachability::Unknown) if waiters.settled => {
            Reachability::NoWaiter { since: park_lost }
        }
        (None, Reachability::Unknown) => Reachability::Unknown,
    };
}

fn disarm(w: &mut Watched) {
    w.read = None;
    w.watch = None;
    w.last_activity = None;
}

/// When the record at `path` was last written, in unix seconds: the one
/// clock for an agent's silence that no monitor's restart can move.
fn written(path: &Path) -> Option<u64> {
    let at = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    Some(at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())
}

/// Read what the record gained. Whether the snapshot is now known to be
/// current: a record that could not be read rules nothing out.
fn refresh(w: &mut Watched) -> bool {
    let Some(r) = w.read.as_mut() else {
        return false;
    };
    let (Ok(polled), Some(written)) = (r.tail.poll(), written(&r.path)) else {
        // What was read no longer describes a record that can be read.
        w.read = None;
        w.snap = Snapshot::default();
        w.last_activity = None;
        return false;
    };
    w.last_activity = Some(written);
    if polled.reset {
        // Replaced or compacted: what was read before describes a record
        // that no longer exists.
        let path = r.path.clone();
        w.read = None;
        return arm(w, path);
    }
    let mut seen: Vec<String> = w.snap.ids().map(str::to_string).collect();
    let mut returned = Vec::new();
    for line in &polled.lines {
        if w.tool == Tool::Claude {
            returned.extend(super::question_state::results_in(&line.text, &w.session));
        }
        if let Some(fact) = r.reader.read(&line.text) {
            if let Fact::Started { id, .. } = &fact
                && !seen.contains(id)
            {
                seen.push(id.clone());
            }
            w.snap.apply(fact);
        }
    }
    stopped(w);
    question_evidence(w, seen, returned, false);
    true
}

/// [`Episode::moved`] for an agent whose inputs moved since its last
/// decision, or whose gate was `held` by what just moved: how a look it
/// owes hears its turns' custody, a lock's release or its connections
/// move, which no fold carries. Nothing is stored: an owed look is stored as no deadline.
fn owe_a_look_if_moved(w: &mut Watched, held: bool) {
    let moved = held || w.decided.as_ref() != Some(&Inputs::of(w));
    if let Some(e) = w.episode.as_mut().filter(|_| moved && w.obligated) {
        e.moved(w.stall);
    }
}

fn no_waiter(w: &Watched) -> bool {
    matches!(
        w.reach,
        crate::cli::agent_state::Reachability::NoWaiter { .. }
    )
}

/// Whether `ep` has an attempt out whose answer has not come back.
fn awaiting_answer(ep: &Option<Episode>) -> bool {
    ep.as_ref().is_some_and(|e| {
        e.state == State::Dispatched
            && e.attempts
                .last()
                .is_some_and(|a| a.disposition == Disposition::Claimed)
    })
}

/// Decide for one agent, persist the result, and say what must be done.
///
/// A dispatch is returned only once the claim behind it is on disk: a side
/// effect with no durable claim could be repeated after a restart. A
/// decision that cannot be read or stored changes nothing, keeps every
/// answer it was given, and is made again only once what failed moves.
fn decision(
    author: &clank_core::ids::AgentLabel,
    w: &mut Watched,
    now: u64,
    gate: Option<Gate>,
    answer: Option<(&AttemptRef, Answer)>,
) -> Vec<Act> {
    let inputs = Inputs::of(w);
    let ctx = Ctx {
        now,
        session: &w.session,
        tool: w.tool,
        transport: transport_for(w.tool),
        gate,
        hold: inputs.hold.clone(),
        in_flight_until: inputs.in_flight_until,
        obligated: inputs.obligated,
        no_waiter: inputs.no_waiter,
        readable: inputs.readable,
        capped: inputs.capped,
        fallback: inputs.fallback.clone(),
        role: &w.role,
        bound: inputs.bound.clone(),
        issued: 0,
        stall: inputs.stall,
        period: inputs.period.clone(),
        quiet_since: inputs.quiet_since,
        moved: w.decided.as_ref() != Some(&inputs),
    };
    let standing = standing(&w.snap, &ctx);
    w.standing = standing.clone().filter(|_| w.obligated);
    w.answers
        .extend(answer.map(|(a, answer)| (a.clone(), answer)));
    if let Some(failing) = w.failing.as_mut().filter(|f| f.held()) {
        if !failing.moved(&w.agent_dir) {
            return Vec::new();
        }
        failing.report(author, now);
    }
    w.awaiting_lock = false;
    // Taken before the reads and writes it stands for: a repair landing
    // between a failure and its hold is then a move, whose event retries.
    let before = Evidence::of(&w.agent_dir);
    // Read only after any answer is kept: a fault here holds new claims,
    // never the results of claims already made.
    let issued = match load_issued(&w.agent_dir) {
        Ok(n) => n,
        Err(e) => {
            #[cfg(test)]
            tests::failure();
            eprintln!(
                "monitor: could not read `{author}`'s issued attempts, so nothing was done: {e}"
            );
            failed(w, now, Cause::State(before), e.to_string());
            return Vec::new();
        }
    };
    let ctx = Ctx { issued, ..ctx };
    let prev = w.episode.clone();
    let mut ep = prev.clone();
    for (attempt, answer) in w.answers.clone() {
        ep = match ep {
            Some(e) if e.session == attempt.session && e.opened_by == attempt.opened_by => {
                Some(answered(e, attempt.n, answer, &ctx))
            }
            other => other,
        };
    }
    // An answer may name a turn the record has already shown.
    let (next, effects) = decide_as(ep, &w.snap, &ctx, standing.as_ref());
    let high = next
        .iter()
        .flat_map(|e| &e.attempts)
        .map(|a| a.n)
        .max()
        .unwrap_or(0);
    // The number is claimed before the episode that uses it, and neither
    // is acted on until both are stored: an attempt's identity must
    // outlive its episode, which a reset may forget.
    let changed = as_stored(&next) != as_stored(&prev);
    let writes = high > issued || changed;
    let permit = match (writes, w.in_flight.take()) {
        (_, Some(held)) => Ok(Some(held)),
        (true, None) => crate::upgrade::writing().map(Some),
        (false, None) => Ok(None),
    };
    let stored = permit.map_err(anyhow::Error::from).and_then(|permit| {
        let Some(held) = &permit else {
            return Ok((permit, Claimed::Stored));
        };
        let episode = changed.then(|| durable(&next));
        let claimed = claim_durably(&w.agent_dir, &w.session, high, episode, held)?;
        Ok((permit, claimed))
    });
    let (permit, claimed) = match stored {
        Ok(stored) => stored,
        Err(e) => {
            #[cfg(test)]
            tests::failure();
            let cause = match e.is::<crate::upgrade::Stale>() {
                true => {
                    tracing::debug!(%author, %e, "recovery left undecided");
                    Cause::Stale { heard: false }
                }
                false => {
                    eprintln!(
                        "monitor: could not record `{author}`'s recovery, so nothing was done: \
                         {e:#}"
                    );
                    Cause::State(before)
                }
            };
            failed(w, now, cause, format!("{e:#}"));
            return Vec::new();
        }
    };
    if claimed == Claimed::Contended {
        tracing::debug!(%author, "recovery left for the agent's lock's release");
        w.awaiting_lock = true;
        return Vec::new();
    }
    w.in_flight = permit.filter(|_| awaiting_answer(&next));
    match (writes, w.failing.as_mut()) {
        (false, Some(failing)) => failing.cause = None,
        _ => w.failing = None,
    }
    w.decided = Some(inputs);
    if let Some(gate) = gate {
        w.held_look = match gate {
            Gate::Hold => Some(HeldLook::Custody),
            Gate::Contended => Some(HeldLook::Lock),
            _ => None,
        };
    }
    w.answers.clear();
    w.episode = next;
    let Some(e) = w.episode.as_ref() else {
        return Vec::new();
    };
    // Its session lost the label, which forgot the episode with the rest
    // of what was known of it: nothing is done for a session not bound.
    if claimed == Claimed::Unbound {
        return Vec::new();
    }
    if let Some(Silence {
        since,
        warned: Some(at),
    }) = e.quiet
        && prev.is_none_or(|p| {
            p.opened_by != e.opened_by || p.quiet.is_none_or(|q| q.warned.is_none())
        })
        && let Err(err) = crate::cli::nudge_log::append(
            &w.agent_dir,
            &crate::cli::nudge_log::Record {
                at,
                attempt: format!("recovery:{}:{}:warning", e.session, e.opened_by),
                trigger: crate::cli::nudge_log::Trigger::Stall,
                text: String::new(),
                outcome: crate::cli::nudge_log::Outcome::Warned {
                    silent: at - since,
                    nudge_in: e.wait.at().map(|n| n - at),
                },
            },
        )
    {
        eprintln!("monitor: could not record `{author}`'s stall warning: {err}");
    }
    effects
        .into_iter()
        .filter_map(|Effect::Dispatch { n, tag, target }| {
            ctx.transport.ok().map(|transport| Act::Dispatch {
                author: author.clone(),
                attempt: AttemptRef {
                    session: e.session.clone(),
                    opened_by: e.opened_by.clone(),
                    n,
                },
                transport,
                text: match (e.action(), e.kind) {
                    (Action::Retry, _) => wake_text(&tag),
                    (Action::Nudge, _) if e.class == STALL => stall_text(&tag),
                    (Action::Nudge, _) => nudge_text(&tag),
                },
                tag,
                target,
            })
        })
        .collect()
}

/// `ep`'s fields as [`durable`] stores them, by which a change is one a
/// restart would see: a gate look owed is stored as no deadline at all.
fn as_stored(ep: &Option<Episode>) -> Option<serde_json::Value> {
    durable(ep).and_then(|e| serde_json::to_value(e).ok())
}

/// Hold `w`'s decisions on `cause`, reporting by the deadline its first
/// failure set.
fn failed(w: &mut Watched, now: u64, cause: Cause, why: String) {
    let (report_by, reported) = w
        .failing
        .as_ref()
        .map_or((now + REPORT_WITHIN, false), |f| (f.report_by, f.reported));
    w.failing = Some(Failing {
        cause: Some(cause),
        why,
        report_by,
        reported,
    });
}

/// What of `ep` must outlive the monitor. A stall's period only once it
/// has been warned on: it re-arms with every record growth, and one lost
/// before then has done nothing a restart could repeat.
fn durable(ep: &Option<Episode>) -> Option<&Episode> {
    ep.as_ref()
        .filter(|e| e.kind != Kind::Stall || e.quiet.as_ref().is_some_and(|q| q.warned.is_some()))
}

/// Whether `e`'s claimed attempt may still go by the transport it was
/// claimed with, judged by the harness it is bound to now: an obsolete claim
/// is refused, never sent another way. A typed send must also be typing
/// into a pane the roster gives that same harness.
fn still_permitted(w: &Watched, e: &Episode, live: &Live) -> Result<(), Unsent> {
    let Some(claimed) = e.attempts.last() else {
        return Err(Unsent::NotCurrent);
    };
    if transport_for(w.tool) != Ok(live.transport) || live.transport.name() != claimed.transport {
        return Err(Unsent::NotCurrent);
    }
    match claimed.transport != Transport::Typed.name() || live.typing_into == Some(w.tool) {
        true => Ok(()),
        false => Err(Unsent::ToolChanged),
    }
}

/// What is true of an agent at a send, derived from disk then rather than
/// from the last fold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Live {
    pub(crate) role: String,
    /// The stable identities of the work it owes.
    pub(crate) work: Vec<String>,
    /// The launch the agent's config binds it to, read at the send.
    pub(crate) bound: Option<Bound>,
    /// The transport asking to send.
    pub(crate) transport: Transport,
    /// The tool the roster gives the pane a typed send will type into.
    pub(crate) typing_into: Option<Tool>,
}

/// When `w` is next looked at with nothing else happening: its episode's
/// deadline or owed gate look, or the end of a delivery's bound. While its
/// decisions are held on a failure, only that failure's report.
fn next_look(w: &Watched) -> Option<u64> {
    if w.awaiting_lock {
        return None;
    }
    if let Some(failing) = w.failing.as_ref().filter(|f| f.held()) {
        return (!failing.reported).then_some(failing.report_by);
    }
    w.episode
        .as_ref()
        .filter(|e| e.live())
        .and_then(|e| e.wait.due_at())
        .into_iter()
        .chain(w.in_flight_until)
        .min()
}

/// Published evidence of working is kept while more than half its window
/// is left, so a record that moves many times a second rewrites nothing.
fn evidenced(
    activity: crate::cli::agent_state::Activity,
    published: Option<&crate::cli::agent_state::AgentState>,
    now: u64,
) -> crate::cli::agent_state::Activity {
    use crate::cli::agent_state::Activity;
    match (&activity, published.map(|p| &p.activity)) {
        (Activity::Working(new), Some(Activity::Working(held)))
            if new.moved >= held.moved && now < half_life(held) =>
        {
            Activity::Working(*held)
        }
        _ => activity,
    }
}

fn half_life(m: &crate::cli::agent_state::Moving) -> u64 {
    m.until - m.until.saturating_sub(m.moved) / 2
}

/// When published evidence of working is looked at again: at its half
/// life, to renew it from the record, and then as it runs out.
fn working_look(activity: &crate::cli::agent_state::Activity, now: u64) -> Option<u64> {
    let crate::cli::agent_state::Activity::Working(m) = activity else {
        return None;
    };
    Some(match half_life(m) {
        half if half > now => half,
        _ => m.until,
    })
}

/// Whether `now` is the activity `was` going on, for its clock. An open
/// turn is one turn whether or not its record is moving: the clock is the
/// turn's, and evidence coming or going does not restart it.
fn continues(
    was: &crate::cli::agent_state::Activity,
    now: &crate::cli::agent_state::Activity,
) -> bool {
    use crate::cli::agent_state::Activity;
    let open = |a: &Activity| matches!(a, Activity::Working(_) | Activity::TurnOpen);
    (open(was) && open(now)) || was == now
}

/// The reason the last fold gave to keep hands off `w`: manual mode, its
/// own question or block, or attendance. Another agent's block is not
/// one: what it withholds is not owed, and what it does not withhold is.
fn hold(w: &Watched) -> Option<crate::cli::agent_state::HandsOff> {
    use crate::cli::agent_state::HandsOff;
    if !w.auto {
        Some(HandsOff::AutoOff)
    } else if w.asking {
        Some(HandsOff::Asking)
    } else if let Some(name) = &w.blocked_on {
        Some(HandsOff::Blocked(name.clone()))
    } else if w.attended {
        Some(HandsOff::Attending)
    } else {
        None
    }
}

/// Whether `w`'s record says where its turns stand: it is being read,
/// its latest turn is the record's, and no Stop was reported that the
/// record cannot place.
fn legible(w: &Watched) -> bool {
    w.read.is_some() && w.snap.anchored() && w.snap.stop() != Some(Stop::Unplaced)
}

/// Whether `w`'s latest turn, as its record has it, ended at the Stop its
/// hook reported its harness would drop a continuation of.
fn capped(w: &Watched) -> bool {
    let Some(stop) = w.projection.stopped.as_ref().filter(|s| s.capped) else {
        return false;
    };
    w.snap
        .latest()
        .filter(|_| w.snap.anchored())
        .is_some_and(|t| {
            t.outcome == Outcome::Completed && stop.turn.as_deref() == Some(t.id.as_str())
        })
}

/// Since when `w`'s record has been silent with work owed: the latest of
/// its last write, the first owed item's arrival and the last delivery to
/// its session, each as recorded on disk. `None` while the record's own
/// time cannot be read: then there is no silence to measure.
fn quiet_since(w: &Watched) -> Option<u64> {
    let written = w.last_activity?;
    Some(
        [w.ledger.owed_since(), w.ledger.last_delivery]
            .into_iter()
            .flatten()
            .fold(written, u64::max),
    )
}

/// The quiet period `w`'s record is in: the file read, and how far.
fn period(w: &Watched) -> Option<String> {
    let (file, read) = w.read.as_ref()?.tail.at();
    Some(format!("{STALL}-{file:x}-{read}"))
}

/// What the agent is doing at `now`, by what its record shows. A turn
/// the record leaves open is working only on evidence: no Stop says it
/// is over, and the record moved inside the stall window.
fn activity(w: &Watched, now: u64) -> crate::cli::agent_state::Activity {
    use crate::cli::agent_state::{Activity, Moving};
    if w.asking {
        return Activity::Asking;
    }
    if w.read.is_none() {
        if !reads(w) {
            return Activity::Unobserved;
        }
        return Activity::Unknown(
            match &w.source {
                Some((_, Some(Source::At(_)))) => "its record could not be read",
                Some((_, Some(_))) => "its record has not appeared yet",
                _ => "no record was found for its session",
            }
            .into(),
        );
    }
    match w.snap.stop() {
        Some(Stop::Unplaced) => {
            return Activity::Unknown(
                "its Stop hook reported a turn's end that its record cannot place".into(),
            );
        }
        Some(Stop::Reported) | None => {}
    }
    let window = w.stall.map_or(STALL_WARN_DEFAULT, |s| s.warn);
    match w.snap.latest().filter(|_| w.snap.anchored()) {
        None => Activity::Unknown("its record shows no turn yet".into()),
        Some(t) => match &t.outcome {
            Outcome::Running => w
                .last_activity
                .map(|moved| Moving {
                    moved,
                    until: moved.saturating_add(window),
                })
                .filter(|m| now < m.until)
                .map_or(Activity::TurnOpen, Activity::Working),
            Outcome::Completed => Activity::Idle,
            Outcome::Failed(class) => Activity::Failed(class.clone()),
            Outcome::Interrupted => Activity::Interrupted,
        },
    }
}

/// The episode's silence watch, if it is watching one: a stall's own, or
/// that of a turn its attempt started. Whether it has warned.
fn watching(e: &Episode) -> Option<bool> {
    let watches = match e.state {
        State::Waiting => e.watches(),
        State::Running => true,
        _ => false,
    };
    e.quiet
        .as_ref()
        .filter(|_| watches)
        .map(|q| q.warned.is_some())
}

/// What a recovering agent reads when nothing is due for it. Unreachable
/// while [`decide_as`] leaves every agent it is to recover an episode.
const NOTHING_DUE: &str = "clank has no next step for it";

/// The case an owed agent's [`Standing`] and episode put it in, given
/// when it is next looked at and what holds its decisions, if anything.
///
/// A harness clank cannot resume and a latched episode are judged after
/// delivery and activity: neither of those calls for a nudge, so the lack
/// of one is not yet what is true of the agent.
///
/// Recovering is said of an agent with a live episode: whatever it waits
/// on, a deadline, a gate look owed or the agent moving, is something the
/// monitor's loop hears.
fn case(
    standing: &Standing,
    episode: Option<&Episode>,
    transport: Result<Transport, &'static str>,
    due: Option<u64>,
    stall: Option<Stall>,
    held: Option<String>,
) -> crate::cli::agent_state::Case {
    use crate::cli::agent_state::{Active, Case, HandsOff};
    let trigger = match standing {
        Standing::HandsOff(why) => return Case::HandsOff(why.clone()),
        Standing::BeingDelivered(until) => return Case::BeingDelivered(*until),
        Standing::Retrying => return Case::Active(Active::NativeRetry),
        Standing::Recover(trigger) => trigger,
    };
    if let Some(why) = held {
        return Case::HandsOff(HandsOff::WaitingForYou(why));
    }
    let warned = episode.and_then(watching);
    if matches!(trigger, Trigger::Stall { .. }) && warned == Some(false) && due.is_some() {
        return Case::Active(Active::Turn);
    }
    if let Err(why) = transport {
        return Case::HandsOff(HandsOff::CannotResume(why.to_string()));
    }
    match episode {
        Some(e) if e.state == State::Escalated => Case::HandsOff(HandsOff::WaitingForYou(
            e.notice.clone().unwrap_or_default(),
        )),
        Some(e) if warned == Some(true) && e.wait.at().is_none() && !e.owes_a_look(stall) => {
            Case::HandsOff(HandsOff::StallNudgeOff)
        }
        Some(e) if e.live() => Case::Recovering,
        _ if due.is_some() => Case::Recovering,
        _ => Case::HandsOff(HandsOff::WaitingForYou(NOTHING_DUE.into())),
    }
}

/// What `w` is owed as status shows it, and the case its last decision's
/// standing puts it in. `None` when nothing is owed, or nothing has been
/// decided for it yet.
fn owing(w: &Watched) -> Option<crate::cli::agent_state::Owing> {
    use crate::cli::agent_state::{OwedItem, Owing};
    use crate::cli::ledger::Delivery;
    let owed = w.ledger.owed();
    let shown = |o: &crate::cli::ledger::Owed| OwedItem {
        kind: o.entry.kind.to_string(),
        what: o.entry.what.clone(),
        since: o.owed_since,
        delivery: o.entry.delivery,
    };
    Some(Owing {
        case: case(
            w.standing.as_ref()?,
            w.episode.as_ref(),
            transport_for(w.tool),
            next_look(w),
            w.stall,
            w.failing.as_ref().and_then(Failing::notice),
        ),
        oldest: shown(owed.first()?),
        undelivered: owed
            .iter()
            .find(|o| o.entry.delivery != Delivery::Delivered)
            .map(shown),
        warn: w.stall.map_or(STALL_WARN_DEFAULT, |s| s.warn),
    })
}

/// How long an owed item may go undelivered before a row says so while
/// `recovery.stall_warn` is off: that setting's own default.
const STALL_WARN_DEFAULT: u64 = 40 * 60;

fn nudge(ep: Option<&Episode>) -> crate::cli::agent_state::Nudge {
    use crate::cli::agent_state::Nudge;
    match ep {
        Some(Episode {
            kind: Kind::Stall,
            state: State::Waiting,
            quiet:
                Some(Silence {
                    since,
                    warned: Some(_),
                }),
            wait,
            ..
        }) => Nudge::Silent {
            since: *since,
            at: wait.at(),
        },
        Some(e) if e.watches() && e.state == State::Waiting => Nudge::Nothing,
        Some(Episode {
            state: State::Running,
            quiet:
                Some(Silence {
                    since,
                    warned: Some(_),
                }),
            wait,
            ..
        }) => Nudge::Silent {
            since: *since,
            at: wait.at(),
        },
        Some(e) => match e.state {
            State::Waiting => e.wait.at().map_or(Nudge::Nothing, Nudge::At),
            State::Dispatched | State::Running => Nudge::InFlight,
            State::Escalated => Nudge::WaitingForYou(e.notice.clone().unwrap_or_default()),
            State::Closed => Nudge::Nothing,
        },
        None => Nudge::Nothing,
    }
}

/// One stable name for `work`, whatever order it was listed in: FNV-1a,
/// so the same work names the same interval across builds and restarts.
fn fallback_identity(work: &[String]) -> String {
    let mut sorted: Vec<&String> = work.iter().collect();
    sorted.sort();
    let mut h: u64 = 0xcbf29ce484222325;
    for item in sorted {
        for b in item.bytes().chain([0]) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    format!("fallback-{h:016x}")
}

/// What storing a decision's claim came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Claimed {
    Stored,
    /// The attempt number was stored, and the episode was not: its session
    /// no longer holds the label.
    Unbound,
    /// Another process held the agent's lock: nothing was stored.
    Contended,
}

/// Store a decision's claim in one transaction, without waiting for the
/// agent's lock (I9): the attempt number `high`, which the stored
/// high-water mark is raised to and never lowered from, and `episode`,
/// when it changed, as `session`'s while that session holds the label.
fn claim_durably(
    agent_dir: &Path,
    session: &str,
    high: u32,
    episode: Option<Option<&Episode>>,
    permit: &crate::upgrade::Permit,
) -> anyhow::Result<Claimed> {
    let session = clank_core::SessionId::parse(session)?;
    let episode = episode
        .map(|e| e.map(stored_episode).transpose())
        .transpose()?;
    let claimed = doc::try_transact(agent_dir, permit, |txn| {
        let issued: u32 = txn.kept(Kept::Issued)?.unwrap_or(0);
        if high > issued {
            txn.keep(Kept::Issued, Some(&high))?;
        }
        Ok(match &episode {
            Some(episode) if !txn.patch(&session, doc::Bound::Recovery, episode.as_ref())? => {
                Claimed::Unbound
            }
            _ => Claimed::Stored,
        })
    })?;
    Ok(claimed.unwrap_or(Claimed::Contended))
}

/// `ep` as stored, naming no session: the binding is its session, and
/// the launch it was opened under is that session's.
fn stored_episode(ep: &Episode) -> anyhow::Result<serde_json::Value> {
    let mut value = serde_json::to_value(ep)?;
    if let Some(fields) = value.as_object_mut() {
        fields.remove("session");
        if let Some(launch) = fields.get_mut("bound").and_then(|b| b.as_object_mut()) {
            launch.remove("session");
        }
    }
    Ok(value)
}

/// The highest attempt number issued, zero when none ever was: control
/// state, not history, and never forgotten with an episode. One that is
/// there but cannot be read is an error, never zero.
pub(crate) fn load_issued(agent_dir: &Path) -> anyhow::Result<u32> {
    Ok(doc::State::load(agent_dir)?
        .kept(Kept::Issued)?
        .unwrap_or(0))
}

#[cfg(test)]
pub(crate) fn store_issued(agent_dir: &Path, n: u32) -> anyhow::Result<()> {
    doc::transact(agent_dir, &crate::upgrade::writing()?, |txn| {
        txn.keep(Kept::Issued, Some(&n))
    })
}

/// What the agent was told when its episode escalated, while it still
/// stands: the reason its pending work is waiting for a person.
pub(crate) fn waiting_for_you(agent_dir: &Path) -> Option<String> {
    load(agent_dir)
        .filter(|ep| ep.state == State::Escalated)
        .and_then(|ep| ep.notice)
}

/// The episode of whichever session holds the label.
pub(crate) fn load(agent_dir: &Path) -> Option<Episode> {
    let (bound, mut episode) = doc::State::load(agent_dir)
        .ok()?
        .current::<serde_json::Map<String, serde_json::Value>>(doc::Bound::Recovery)
        .ok()??;
    episode.insert("session".into(), bound.id.as_str().into());
    if let Some(launch) = episode.get_mut("bound").and_then(|b| b.as_object_mut()) {
        launch.insert("session".into(), bound.id.as_str().into());
    }
    serde_json::from_value(serde_json::Value::Object(episode)).ok()
}

/// Persist, or remove, the agent's episode, as its session's.
#[cfg(test)]
pub(crate) fn store(agent_dir: &Path, ep: Option<&Episode>) -> anyhow::Result<()> {
    let permit = crate::upgrade::writing()?;
    let session = match ep {
        Some(ep) => clank_core::SessionId::parse(&ep.session)?,
        None => {
            doc::State::load(agent_dir)?
                .binding()?
                .ok_or_else(|| anyhow::anyhow!("no session is bound"))?
                .id
        }
    };
    let value = ep.map(stored_episode).transpose()?;
    let patched = doc::transact(agent_dir, &permit, |txn| {
        txn.patch(&session, doc::Bound::Recovery, value.as_ref())
    })?;
    anyhow::ensure!(patched, "the episode's session is not bound");
    Ok(())
}

/// A helper's answer to one attempt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Reply {
    pub(crate) session: String,
    pub(crate) opened_by: String,
    pub(crate) n: u32,
    pub(crate) answer: ReplyAnswer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) started: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReplyAnswer {
    Submitted,
    Refused,
    Indeterminate,
}

impl Reply {
    /// The attempt this reply answers.
    pub(crate) fn attempt(&self) -> AttemptRef {
        AttemptRef {
            session: self.session.clone(),
            opened_by: self.opened_by.clone(),
            n: self.n,
        }
    }

    pub(crate) fn answer(&self) -> Answer {
        match self.answer {
            ReplyAnswer::Submitted => Answer::Submitted {
                started: self.started.clone(),
            },
            ReplyAnswer::Refused => Answer::Refused,
            ReplyAnswer::Indeterminate => Answer::Indeterminate,
        }
    }
}

/// How an agent of `tool` hears that recovery will retry its failed turn:
/// a helper hands it the wake, or the turn's own notice says so.
pub(crate) fn retry_announcement(tool: Tool) -> &'static str {
    match transport_for(tool) {
        Ok(Transport::Helper) => "helper",
        _ => "notice",
    }
}

/// Append one turn a harness reported for itself, for its session. The
/// monitor is the record's only writer.
pub(crate) fn observe(agent_dir: &Path, line: &serde_json::Value) -> std::io::Result<()> {
    let _permit = crate::upgrade::writing()?;
    use std::io::Write as _;
    std::fs::create_dir_all(agent_dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(observed_path(agent_dir))?;
    writeln!(f, "{line}")
}

/// The wake a dispatched attempt submits: the agent's ordinary pending
/// work, carrying the attempt's tag so its turn is recognisable.
pub(crate) fn wake_text(tag: &str) -> String {
    format!(
        "Your previous turn failed on a provider error. Clank is retrying \
         ({tag}): check your pending work with `clank status` and carry on."
    )
}

/// What a stall's nudge submits, carrying the attempt's tag.
pub(crate) fn stall_text(tag: &str) -> String {
    format!(
        "Clank has seen nothing from your turn for a while and you have pending work \
         ({tag}): if you are stuck, check it with `clank status` and carry on."
    )
}

/// What an idle or blind nudge submits: a hint to look at pending work,
/// never the work itself, carrying the attempt's tag.
pub(crate) fn nudge_text(tag: &str) -> String {
    format!(
        "Clank sees you stopped with pending work ({tag}): check it with \
         `clank status` and carry on. If you are waiting on background work, attend it \
         instead: `clank attend <name>` for a subagent, `clank run` for shell work."
    )
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Reports changes where the records recovery follows live.
///
/// Watches are set up on a thread of their own: on macOS one costs
/// seconds, which the monitor's loop cannot spend.
pub(crate) struct RecordWatch {
    commands: std::sync::mpsc::Sender<(WatchKey, bool)>,
}

type Backend = Box<dyn notify::Watcher + Send>;

/// The directories watched for records written in place: every `*.jsonl`
/// in one has its writes followed. A harness keeps few transcripts beside
/// the one followed, while a recursive root, under which a rollout is
/// still to be found, holds every session ever recorded and is followed
/// for its entries alone.
type Followed = std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<PathBuf>>>;

/// A path as the backend reports it: canonical where it still exists, and
/// through its directory where it does not.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize()
        .ok()
        .or_else(|| {
            let dir = path.parent()?.canonicalize().ok()?;
            Some(dir.join(path.file_name()?))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

impl RecordWatch {
    pub(crate) fn spawn(changed: tokio::sync::mpsc::UnboundedSender<RecordEvent>) -> Self {
        Self::spawn_with(changed, |handler, followed| {
            let watcher = crate::proc_identity::tree_watch::KernelWatcher::new(
                move |path: &Path| {
                    path.extension().is_some_and(|ext| ext == "jsonl")
                        && path.parent().is_some_and(|dir| {
                            followed
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .contains(dir)
                        })
                },
                handler,
            )?;
            Ok(Box::new(watcher) as Backend)
        })
    }

    pub(crate) fn spawn_with(
        changed: tokio::sync::mpsc::UnboundedSender<RecordEvent>,
        backend: impl FnOnce(
            Box<dyn FnMut(notify::Result<notify::Event>) + Send>,
            Followed,
        ) -> notify::Result<Backend>
        + Send
        + 'static,
    ) -> Self {
        let (commands, rx) = std::sync::mpsc::channel::<(WatchKey, bool)>();
        std::thread::spawn(move || {
            // The canonical directory of each installed watch: events name
            // canonical paths, the driver its own.
            let watches = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::<
                WatchKey,
                PathBuf,
            >::new()));
            let (seen, to) = (watches.clone(), changed.clone());
            let handler = Box::new(move |res: notify::Result<notify::Event>| {
                let mut watches = seen.lock().unwrap_or_else(|p| p.into_inner());
                if let Err(e) = &res {
                    // Blamed on the watches it names; one naming none may
                    // be any of them. Each is let go here, so the driver's
                    // next install is a real one.
                    let failed: Vec<_> = e.paths.iter().map(|p| canonical(p)).collect();
                    watches.retain(|watch, dir| {
                        let lost = failed.is_empty() || failed.contains(dir);
                        if lost {
                            let _ = to.send(RecordEvent::Failed {
                                watch: watch.clone(),
                            });
                        }
                        !lost
                    });
                    return;
                }
                let paths = match crate::fs_notice::notice(&res) {
                    crate::fs_notice::Notice::Changed(paths) => paths,
                    // A pass reading a record is no change to it.
                    crate::fs_notice::Notice::Read | crate::fs_notice::Notice::Failed(_) => return,
                    // What changed is not known, so every record watched
                    // is read again.
                    crate::fs_notice::Notice::Rescan => {
                        for watch in watches.keys() {
                            let _ = to.send(RecordEvent::Changed {
                                watch: watch.clone(),
                                path: watch.dir.clone(),
                            });
                        }
                        return;
                    }
                };
                for path in paths {
                    let at = canonical(path);
                    for (watch, dir) in watches.iter() {
                        let under = if watch.recursive {
                            at.starts_with(dir)
                        } else {
                            at == *dir || at.parent() == Some(dir.as_path())
                        };
                        if under {
                            let rel = at.strip_prefix(dir).unwrap_or(&at);
                            let _ = to.send(RecordEvent::Changed {
                                watch: watch.clone(),
                                path: watch.dir.join(rel),
                            });
                        }
                    }
                }
            });
            let followed = Followed::default();
            let mut watcher = match backend(handler, followed.clone()) {
                Ok(w) => Some(w),
                Err(e) => {
                    eprintln!("monitor: recovery cannot watch records on this machine: {e}");
                    None
                }
            };
            for (watch, on) in rx {
                let installed = watches
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains_key(&watch);
                if !on {
                    if installed {
                        watches
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .remove(&watch);
                        followed
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .remove(&watch.dir);
                        if let Some(w) = watcher.as_mut() {
                            let _ = w.unwatch(&watch.dir);
                        }
                    }
                    continue;
                }
                let mode = if watch.recursive {
                    notify::RecursiveMode::Recursive
                } else {
                    notify::RecursiveMode::NonRecursive
                };
                let set = match watcher.as_mut() {
                    _ if installed => Ok(()),
                    Some(w) => {
                        if !watch.recursive {
                            followed
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .insert(watch.dir.clone());
                        }
                        // A watch the backend gave up on may still be
                        // registered with it.
                        let _ = w.unwatch(&watch.dir);
                        w.watch(&watch.dir, mode).map_err(|e| e.to_string())
                    }
                    None => Err("no watch backend".into()),
                };
                let _ = changed.send(match set {
                    // Whatever changed while the watch was being set up is
                    // read now.
                    Ok(()) => {
                        watches
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(watch.clone(), canonical(&watch.dir));
                        RecordEvent::Changed {
                            path: watch.dir.clone(),
                            watch,
                        }
                    }
                    Err(e) => {
                        eprintln!("monitor: cannot watch {}: {e}", watch.dir.display());
                        RecordEvent::Failed { watch }
                    }
                });
            }
        });
        Self { commands }
    }

    pub(crate) fn watch(&self, watch: WatchKey) {
        let _ = self.commands.send((watch, true));
    }

    pub(crate) fn unwatch(&self, watch: WatchKey) {
        let _ = self.commands.send((watch, false));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        static ON_FAILURE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Run `other` on this thread when a decision's read or write of the
    /// agent's state next fails, before its hold is installed.
    fn on_failure(other: impl FnOnce() + 'static) {
        ON_FAILURE.with(|h| *h.borrow_mut() = Some(Box::new(other)));
    }

    pub(super) fn failure() {
        if let Some(hook) = ON_FAILURE.with(|h| h.borrow_mut().take()) {
            hook();
        }
    }

    thread_local! {
        static ENABLED: std::cell::RefCell<Vec<(Tool, Option<Transport>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The capability this test thread pretends `tool` has passed.
    pub(crate) fn enable(tool: Tool, transport: Option<Transport>) {
        ENABLED.with(|e| e.borrow_mut().push((tool, transport)));
    }

    pub(super) fn enabled(tool: Tool) -> Option<Option<Transport>> {
        ENABLED.with(|e| {
            e.borrow()
                .iter()
                .rev()
                .find(|(t, _)| *t == tool)
                .map(|(_, x)| *x)
        })
    }

    fn ctx(now: u64, transport: Option<Transport>, gate: Option<Gate>) -> Ctx<'static> {
        Ctx {
            now,
            session: "s1",
            tool: Tool::OpenCode,
            transport: transport.ok_or(crate::cli::resume::NO_CANDIDATE),
            gate,
            hold: None,
            in_flight_until: None,
            obligated: false,
            no_waiter: false,
            readable: true,
            fallback: None,
            role: "",
            bound: None,
            issued: 0,
            stall: None,
            period: None,
            quiet_since: None,
            moved: true,
            capped: false,
        }
    }

    /// Why the episode left the agent to a person, once it has.
    fn told(ep: &Option<Episode>) -> Option<&str> {
        ep.as_ref()
            .filter(|e| e.state == State::Escalated)
            .and_then(|e| e.notice.as_deref())
    }

    fn started(id: &str) -> Fact {
        Fact::Started {
            id: id.into(),
            text: None,
        }
    }

    fn ended(id: &str, outcome: Outcome) -> Fact {
        Fact::Ended {
            id: Some(id.into()),
            outcome,
        }
    }

    fn failed(id: &str, class: &str) -> Fact {
        ended(id, Outcome::Failed(class.into()))
    }

    fn snap(facts: impl IntoIterator<Item = Fact>) -> Snapshot {
        let mut s = Snapshot::default();
        for f in facts {
            s.apply(f);
        }
        s
    }

    const HELPER: Option<Transport> = Some(Transport::Helper);
    const GO: Option<Gate> = Some(Gate::Go);

    /// What a decision does besides marking an attempt unanswered for the
    /// nudge history.
    fn acting(fx: &[Effect]) -> Vec<&Effect> {
        fx.iter().filter(|_| true).collect()
    }

    fn submitted(e: Episode, n: u32, started: Option<&str>, now: u64) -> Episode {
        answered(
            e,
            n,
            Answer::Submitted {
                started: started.map(str::to_string),
            },
            &ctx(now, HELPER, None),
        )
    }

    #[test]
    fn classes_earn_retries_or_a_person() {
        assert_eq!(retries("server_overloaded"), &[60, 300, 900]);
        assert_eq!(retries("overloaded"), &[60, 300, 900]);
        assert_eq!(retries("max_output_tokens"), &[60]);
        assert_eq!(retries("other"), &[300]);
        assert_eq!(retries("something new"), &[300]);
        for fatal in [
            "authentication_failed",
            "billing_error",
            "usage_limit_exceeded",
        ] {
            assert!(retries(fatal).is_empty(), "{fatal}");
        }
    }

    /// Fail, retry, the retry fails: the second attempt targets the turn
    /// that failed last, not the one that opened the episode.
    #[test]
    fn a_failed_retry_is_the_next_attempts_target() {
        let mut s = snap([started("t1"), failed("t1", "server_error")]);
        let (ep, fx) = decide(None, &s, &ctx(0, HELPER, None));
        assert!(acting(&fx).is_empty());
        let ep = ep.unwrap();
        assert_eq!((ep.state, ep.wait.at()), (State::Waiting, Some(60)));

        let (ep, fx) = decide(Some(ep), &s, &ctx(60, HELPER, GO));
        let tag = "clank-recovery-t1-1".to_string();
        assert_eq!(
            fx,
            [Effect::Dispatch {
                n: 1,
                tag: tag.clone(),
                target: "t1".into()
            }]
        );
        let ep = submitted(ep.unwrap(), 1, Some("a1"), 61);
        s.apply(started("a1"));
        let (ep, _) = decide(Some(ep), &s, &ctx(62, HELPER, None));
        assert_eq!(ep.as_ref().unwrap().state, State::Running);

        s.apply(failed("a1", "server_error"));
        let (ep, fx) = decide(ep, &s, &ctx(70, HELPER, None));
        assert!(acting(&fx).is_empty());
        let ep = ep.unwrap();
        assert_eq!(ep.state, State::Waiting);
        assert_eq!(
            ep.wait.at(),
            Some(370),
            "the second wait, not the first again"
        );
        assert_eq!(ep.opened_by, "t1", "still the same episode");

        let (_, fx) = decide(Some(ep), &s, &ctx(370, HELPER, GO));
        assert_eq!(
            fx,
            [Effect::Dispatch {
                n: 2,
                tag: "clank-recovery-t1-2".into(),
                target: "a1".into()
            }]
        );
    }

    /// A retry that fails with a class no retry can fix stops there, even
    /// with budget left under the class that opened the episode.
    #[test]
    fn a_retrys_own_class_decides_what_follows_it() {
        let mut s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
        let ep = submitted(ep, 1, Some("a1"), 61);
        s.apply(started("a1"));
        s.apply(failed("a1", "authentication_failed"));
        let (ep, fx) = decide(Some(ep), &s, &ctx(62, HELPER, None));
        assert!(fx.is_empty());
        assert!(told(&ep).is_some_and(|t| t.contains("needs a person")));
        assert_eq!(ep.unwrap().class, "authentication_failed");
    }

    /// A batch that holds a failure and a person's next turn decides once,
    /// on the person's turn: nothing opens and nobody is told.
    #[test]
    fn a_batch_decides_on_where_it_ends() {
        let s = snap([started("t1"), failed("t1", "billing_error"), started("t2")]);
        assert_eq!(decide(None, &s, &ctx(0, None, None)), (None, Vec::new()));
    }

    /// A deadline that finds a newer turn in the record dispatches nothing.
    #[test]
    fn a_due_retry_rereads_before_it_acts() {
        let mut s = snap([started("7"), failed("7", "unknown")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        s.apply(started("8"));
        let (ep, fx) = decide(ep, &s, &ctx(300, HELPER, GO));
        assert!(acting(&fx).is_empty());
        assert_eq!(ep.unwrap().state, State::Closed);
    }

    /// Exhausted, a duplicate report, then a person's turn that fails too.
    #[test]
    fn escalation_is_latched_until_a_new_turn_fails() {
        let mut s = snap([started("t1"), failed("t1", "max_output_tokens")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
        let ep = submitted(ep, 1, Some("a1"), 61);
        s.apply(started("a1"));
        s.apply(failed("a1", "max_output_tokens"));
        let (ep, _) = decide(Some(ep), &s, &ctx(62, HELPER, None));
        assert!(told(&ep).is_some_and(|t| t.contains("did not recover")));
        s.apply(failed("a1", "max_output_tokens"));
        let (ep, fx) = decide(ep, &s, &ctx(63, HELPER, GO));
        assert!(fx.is_empty(), "{fx:?}");
        assert_eq!(ep.as_ref().unwrap().state, State::Escalated);

        s.apply(started("p1"));
        let (ep, fx) = decide(ep, &s, &ctx(80, None, None));
        assert!(acting(&fx).is_empty());
        assert_eq!(
            ep.as_ref().unwrap().state,
            State::Closed,
            "a person's turn is the reset"
        );
        s.apply(failed("p1", "server_error"));
        let (ep, _) = decide(ep, &s, &ctx(90, None, None));
        assert_eq!(ep.as_ref().unwrap().opened_by, "p1");
        assert!(told(&ep).is_some(), "a new failure is told");
    }

    /// A person's turn that fails in the same batch that ended the last
    /// escalation is a new failure, and is told.
    #[test]
    fn a_new_failure_read_with_the_reset_is_told() {
        let mut s = snap([started("t1"), failed("t1", "billing_error")]);
        let (ep, _) = decide(None, &s, &ctx(0, None, None));
        assert!(told(&ep).is_some());
        s.apply(started("p1"));
        s.apply(failed("p1", "billing_error"));
        let (ep, _) = decide(ep, &s, &ctx(10, None, None));
        assert_eq!(ep.as_ref().unwrap().opened_by, "p1");
        assert!(told(&ep).is_some());
    }

    #[test]
    fn an_interruption_is_not_a_failure() {
        let s = snap([started("t1"), ended("t1", Outcome::Interrupted)]);
        assert_eq!(decide(None, &s, &ctx(2400, HELPER, GO)), (None, Vec::new()));
    }

    #[test]
    fn without_a_transport_a_failure_is_told_once_and_left_to_a_person() {
        let s = snap([started("t1"), failed("t1", "server_overloaded")]);
        let (ep, _) = decide(None, &s, &ctx(0, None, None));
        assert!(told(&ep).is_some_and(|t| t.contains("no way to resume")));
        let (ep, fx) = decide(ep, &s, &ctx(5, None, GO));
        assert!(acting(&fx).is_empty());
        assert_eq!(ep.unwrap().state, State::Escalated);
    }

    #[test]
    fn a_fatal_class_escalates_without_an_attempt() {
        let s = snap([started("t1"), failed("t1", "authentication_failed")]);
        let (ep, _) = decide(None, &s, &ctx(0, HELPER, None));
        assert!(told(&ep).is_some());
        assert!(ep.unwrap().attempts.is_empty());
    }

    /// A claim with no answer by its deadline — the monitor died, or the
    /// transport hung — may have reached the harness and is never replayed.
    #[test]
    fn an_unanswered_claim_escalates_at_its_deadline() {
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0;
        assert_eq!(ep.as_ref().unwrap().wait.at(), Some(60 + ANSWER_WITHIN));
        let (ep, fx) = decide(ep, &s, &ctx(60 + ANSWER_WITHIN - 1, HELPER, GO));
        assert!(acting(&fx).is_empty());
        let (ep, fx) = decide(ep, &s, &ctx(60 + ANSWER_WITHIN, HELPER, GO));
        assert!(fx.is_empty(), "{fx:?}");
        assert!(told(&ep).is_some());
        let ep = ep.unwrap();
        assert_eq!(ep.state, State::Escalated);
        assert_eq!(ep.attempts[0].disposition, Disposition::Indeterminate);
    }

    #[test]
    fn a_submitted_attempt_is_confirmed_or_escalates_within_its_bound() {
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
        let ep = submitted(ep, 1, None, 61);
        assert_eq!(ep.wait.at(), Some(60 + CONFIRM_WITHIN));
        let (ep, _) = decide(Some(ep), &s, &ctx(60 + CONFIRM_WITHIN, HELPER, GO));
        assert!(
            told(&ep).is_some_and(|t| t.contains("never seen")),
            "{ep:?}"
        );
    }

    /// Until the transport answers, a new turn may be the attempt's own
    /// under an id only the answer names; it is not mistaken for a person.
    #[test]
    fn a_turn_during_an_unanswered_claim_waits_for_the_answer() {
        let mut s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0;
        s.apply(started("a1"));
        let (ep, _) = decide(ep, &s, &ctx(61, HELPER, None));
        assert_eq!(ep.as_ref().unwrap().state, State::Dispatched);
        let ep = submitted(ep.unwrap(), 1, Some("a1"), 62);
        let (ep, _) = decide(Some(ep), &s, &ctx(62, HELPER, None));
        assert_eq!(ep.unwrap().state, State::Running);
    }

    #[test]
    fn a_turn_carrying_the_attempts_tag_is_the_attempt() {
        let mut s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
        let ep = submitted(ep, 1, None, 61);
        s.apply(Fact::Started {
            id: "p9".into(),
            text: Some(wake_text("clank-recovery-t1-1")),
        });
        let (ep, _) = decide(Some(ep), &s, &ctx(62, HELPER, None));
        assert_eq!(ep.unwrap().state, State::Running);
    }

    #[test]
    fn a_native_retry_holds_the_episode_and_its_success_closes_it() {
        let mut s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        s.apply(Fact::NativeRetry);
        let (ep, fx) = decide(ep, &s, &ctx(60, HELPER, GO));
        assert!(fx.is_empty(), "held while the harness retries");
        assert_eq!(
            ep.as_ref().unwrap().wait,
            Wait::Event,
            "until the record moves"
        );
        let unmoved = Ctx {
            moved: false,
            ..ctx(61, HELPER, None)
        };
        let still = decide(ep.clone(), &s, &unmoved).0;
        assert_eq!(
            still.as_ref().unwrap().wait,
            Wait::Event,
            "a fold that moved nothing"
        );
        let asked = decide(ep.clone(), &s, &ctx(61, HELPER, None)).0;
        assert_eq!(
            asked.as_ref().unwrap().wait,
            Wait::Gate,
            "a fold that moved something"
        );
        let (looked, fx) = decide(asked, &s, &ctx(62, HELPER, GO));
        assert!(fx.is_empty());
        assert_eq!(
            looked.unwrap().wait,
            Wait::Event,
            "its look spent, still retrying"
        );
        s.apply(ended("t1", Outcome::Completed));
        let (ep, fx) = decide(ep, &s, &ctx(61, HELPER, None));
        assert!(acting(&fx).is_empty());
        assert_eq!(ep.unwrap().state, State::Closed);
    }

    #[test]
    fn a_held_gate_waits_and_an_end_of_need_forgets_the_episode() {
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let (ep, fx) = decide(ep, &s, &ctx(60, HELPER, Some(Gate::Hold)));
        assert!(acting(&fx).is_empty());
        assert_eq!(
            ep.as_ref().unwrap().wait,
            Wait::Event,
            "held: nothing polls"
        );
        let unmoved = Ctx {
            moved: false,
            ..ctx(90, HELPER, None)
        };
        assert_eq!(
            decide(ep.clone(), &s, &unmoved).0.unwrap().wait,
            Wait::Event,
            "a fold that moved nothing asks nothing"
        );
        let (resumed, _) = decide(ep.clone(), &s, &ctx(90, HELPER, None));
        assert_eq!(
            resumed.unwrap().wait,
            Wait::Gate,
            "a fold that moved something owes the gate a look"
        );
        for end in [Gate::SessionChanged, Gate::ObligationCleared] {
            assert_eq!(
                decide(ep.clone(), &s, &ctx(120, HELPER, Some(end))),
                (None, Vec::new()),
                "{end:?}"
            );
        }
    }

    #[test]
    fn a_refused_attempt_is_left_to_a_person_and_its_turn_is_never_tried_again() {
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
        let ep = answered(ep, 1, Answer::Refused, &ctx(61, HELPER, None));
        assert_eq!(ep.state, State::Escalated);
        let (ep, fx) = decide(Some(ep), &s, &ctx(5000, HELPER, GO));
        assert!(acting(&fx).is_empty());
        assert!(
            told(&ep).is_some_and(|t| t.contains("not where clank left it")),
            "{ep:?}"
        );
        assert_eq!(ep.unwrap().attempts.len(), 1, "latched, not reopened");
    }

    #[test]
    fn an_indeterminate_answer_escalates_and_is_never_replayed() {
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
        let ep = answered(ep, 1, Answer::Indeterminate, &ctx(61, HELPER, None));
        assert_eq!(ep.state, State::Escalated);
        let (_, fx) = decide(Some(ep), &s, &ctx(5000, HELPER, GO));
        assert!(acting(&fx).is_empty());
    }

    /// After an attempt's outcome became uncertain and escalated, its turn
    /// showing up late is still that attempt: its failure keeps the latch
    /// and the spent budget, and only its finishing closes the episode.
    #[test]
    fn a_late_uncertain_attempt_keeps_its_escalation_until_it_finishes() {
        let tagged = |id: &str| Fact::Started {
            id: id.into(),
            text: Some(wake_text("clank-recovery-t1-1")),
        };
        type Uncertain = fn(Episode) -> Episode;
        let answered_indeterminate: Uncertain =
            |ep| answered(ep, 1, Answer::Indeterminate, &ctx(61, HELPER, None));
        let named_unconfirmed: Uncertain = |ep| {
            let ep = submitted(ep, 1, Some("clank-recovery-t1-1"), 61);
            let s = snap([started("t1"), failed("t1", "server_error")]);
            decide(Some(ep), &s, &ctx(60 + CONFIRM_WITHIN, HELPER, GO))
                .0
                .unwrap()
        };
        let confirm_timed_out: Uncertain = |ep| {
            let ep = submitted(ep, 1, None, 61);
            let s = snap([started("t1"), failed("t1", "server_error")]);
            decide(Some(ep), &s, &ctx(60 + CONFIRM_WITHIN, HELPER, GO))
                .0
                .unwrap()
        };
        for (how, uncertain) in [
            ("indeterminate", answered_indeterminate),
            ("unconfirmed", confirm_timed_out),
            ("named, unconfirmed", named_unconfirmed),
        ] {
            for (late, id) in [("tag id", "clank-recovery-t1-1"), ("wake text", "p7")] {
                let mut s = snap([started("t1"), failed("t1", "server_error")]);
                let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
                let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
                let ep = uncertain(ep);
                assert_eq!(ep.state, State::Escalated, "{how}");
                s.apply(if late == "tag id" {
                    started(id)
                } else {
                    tagged(id)
                });
                s.apply(failed(id, "server_error"));
                let (after, fx) = decide(Some(ep.clone()), &s, &ctx(500, HELPER, GO));
                let after = after.unwrap();
                assert_eq!(
                    (after.state, after.opened_by.as_str()),
                    (State::Escalated, "t1"),
                    "{how} {late}"
                );
                assert_eq!(after.attempts.len(), 1, "{how} {late}: no fresh budget");
                assert!(fx.is_empty(), "{how} {late}: {fx:?}");

                let mut s = snap([started("t1"), failed("t1", "server_error")]);
                s.apply(if late == "tag id" {
                    started(id)
                } else {
                    tagged(id)
                });
                s.apply(ended(id, Outcome::Completed));
                let (after, _) = decide(Some(ep), &s, &ctx(500, HELPER, GO));
                assert_eq!(
                    after.unwrap().state,
                    State::Closed,
                    "{how} {late}: recovered"
                );
            }
        }
    }

    /// An uncertain attempt whose turn nobody named: a newer turn that fails
    /// may be it, so the latch holds; one that finishes ends the episode.
    #[test]
    fn an_unnamed_uncertain_attempt_is_not_mistaken_for_a_reset() {
        let mut s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
        let ep = answered(ep, 1, Answer::Indeterminate, &ctx(61, HELPER, None));
        s.apply(started("x9"));
        s.apply(failed("x9", "server_error"));
        let (after, fx) = decide(Some(ep.clone()), &s, &ctx(70, HELPER, GO));
        assert_eq!(after.unwrap().opened_by, "t1");
        assert!(fx.is_empty(), "{fx:?}");
        let mut s = snap([started("t1"), failed("t1", "server_error"), started("x9")]);
        s.apply(ended("x9", Outcome::Completed));
        assert_eq!(
            decide(Some(ep), &s, &ctx(70, HELPER, GO)).0.unwrap().state,
            State::Closed
        );
    }

    #[test]
    fn an_answer_for_another_attempt_changes_nothing() {
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = decide(None, &s, &ctx(0, HELPER, None)).0;
        let ep = decide(ep, &s, &ctx(60, HELPER, GO)).0.unwrap();
        let after = answered(ep.clone(), 2, Answer::Indeterminate, &ctx(61, HELPER, None));
        assert_eq!(after, ep);
    }

    #[test]
    fn an_absent_transport_is_not_an_attempt_but_cannot_wait_forever() {
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let mut ep = decide(None, &s, &ctx(0, HELPER, None)).0.unwrap();
        let mut now = 60;
        for _ in 0..UNAVAILABLE_LIMIT {
            ep = decide(Some(ep), &s, &ctx(now, HELPER, GO)).0.unwrap();
            let n = ep.attempts.last().unwrap().n;
            ep = answered(ep, n, Answer::Unavailable, &ctx(now, HELPER, None));
            now += UNAVAILABLE_WAIT;
        }
        assert_eq!(
            ep.spent(),
            0,
            "no budget was spent on a transport that was not there"
        );
        assert_eq!(ep.state, State::Escalated);
        let notice = ep.notice.unwrap();
        assert!(
            notice.contains("no recovery helper was there in 3 tries"),
            "{notice}"
        );
        assert!(notice.contains("may have unloaded"), "{notice}");
        assert!(notice.contains("typing into the agent's pane"), "{notice}");
    }

    /// A helper that was not there is recorded as that, with OpenCode's
    /// idle unload as a possible cause, not a certain one.
    #[test]
    fn a_missing_helper_is_recorded_as_missing_with_a_possible_cause() {
        use crate::cli::nudge_log::Outcome;
        let (mut d, dir, _record, attempt, _) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        d.answer(&label(), &attempt, Answer::Unavailable, 61);
        let recorded = nudged(dir.path());
        let [record] = &recorded[..] else {
            panic!("{recorded:?}")
        };
        let Outcome::Refused { reason } = &record.outcome else {
            panic!("{record:?}")
        };
        assert!(
            reason.starts_with("no recovery helper was there to try ("),
            "{reason}"
        );
        assert!(reason.contains("may have unloaded"), "{reason}");

        let (mut d, codex, _record, attempt, _) = dispatched_attempt(
            Tool::Codex,
            Transport::CodexStart,
            &[&line(STARTED, "t1"), &line(FAILED, "t1")],
        );
        d.answer(&label(), &attempt, Answer::Unavailable, 61);
        assert_eq!(
            nudged(codex.path())[0].outcome,
            Outcome::Refused {
                reason: "no codex-start was there to try".into()
            }
        );
    }

    #[test]
    fn records_are_read_for_turns_and_never_for_quoted_text() {
        let read = |tool, lines: &[&str]| {
            let mut r = RecordReader::new(tool, "s1");
            lines.iter().filter_map(|l| r.read(l)).collect::<Vec<_>>()
        };
        assert_eq!(
            read(
                Tool::Codex,
                &[
                    r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"a"}}"#,
                    r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","last_agent_message":null,"error":{"message":"Selected model is at capacity. Please try a different model.","codex_error_info":"server_overloaded"}}}"#,
                    r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"b","error":null}}"#,
                    r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"c","reason":"interrupted"}}"#,
                    r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"{\"error\":{\"message\":\"Selected model is at capacity.\",\"codex_error_info\":\"server_overloaded\"}}"}]}}"#,
                ]
            ),
            [
                started("a"),
                failed("a", "server_overloaded"),
                ended("b", Outcome::Completed),
                ended("c", Outcome::Interrupted),
            ],
            "quoted in a message, it is something somebody said"
        );
        assert_eq!(
            read(
                Tool::Claude,
                &[
                    r#"{"type":"user","promptId":"p1","message":{"content":"do it"}}"#,
                    r#"{"type":"user","promptId":"p1","message":{"content":[{"type":"tool_result","content":"x"}]}}"#,
                    r#"{"type":"assistant","isApiErrorMessage":true,"error":"rate_limit","apiErrorStatus":429}"#,
                ]
            ),
            [
                Fact::Started {
                    id: "p1".into(),
                    text: Some("do it".into())
                },
                Fact::Ended {
                    id: None,
                    outcome: Outcome::Failed("rate_limit".into())
                },
            ],
            "a tool result belongs to the turn already started"
        );
        assert_eq!(
            read(
                Tool::Grok,
                &[
                    r#"{"type":"turn_started","turn_number":3}"#,
                    r#"{"type":"turn_ended","outcome":"error"}"#,
                    r#"{"type":"turn_ended","outcome":"cancelled","cancellation_category":"mid_turn_abort"}"#,
                ]
            ),
            [
                started("3"),
                Fact::Ended {
                    id: None,
                    outcome: Outcome::Failed("unknown".into())
                },
                Fact::Ended {
                    id: None,
                    outcome: Outcome::Interrupted
                },
            ]
        );
        assert_eq!(
            read(
                Tool::OpenCode,
                &[
                    r#"{"session":"s1","turn":"started","id":"m1"}"#,
                    r#"{"session":"s0","turn":"failed","id":"x","class":"billing_error"}"#,
                    r#"{"session":"s1","turn":"retry"}"#,
                    r#"{"session":"s1","turn":"failed","id":"m1","class":"server_error"}"#,
                    r#"{"turn":"failed","id":"m1","class":"server_error"}"#,
                ]
            ),
            [
                started("m1"),
                Fact::NativeRetry,
                failed("m1", "server_error")
            ],
            "another session's report, or one naming none, is not this session's turn"
        );
    }

    /// A bound agent whose record is the file at `record`.
    fn facts(
        tool: &str,
        dir: &Path,
        record: &Path,
        session: &str,
        obligated: bool,
        delivering: bool,
    ) -> Facts {
        let session: clank_core::agent_config::Session =
            serde_json::from_value(serde_json::json!({
                "id": session,
                "tool": tool,
                "updated_at": "2026-10-05T00:00:00Z",
                "transcript": record,
            }))
            .unwrap();
        crate::agent_store::state::tests::bind_session(dir, &session);
        Facts {
            author: label(),
            agent_dir: dir.to_path_buf(),
            session,
            auto: true,
            ledger: crate::cli::ledger::Ledger::owing_if(obligated && !delivering),
            role: "master".into(),
            work: vec!["continue plan=p".into()],
            blind_nudge: None,
            stall: None,
            attended: false,
            blocked_on: None,
            asking: false,
            projection: Default::default(),
        }
    }

    fn codex_facts(
        dir: &Path,
        rollout: &Path,
        session: &str,
        obligated: bool,
        delivering: bool,
    ) -> Facts {
        facts("codex", dir, rollout, session, obligated, delivering)
    }

    fn label() -> clank_core::ids::AgentLabel {
        clank_core::ids::AgentLabel::parse("agent").unwrap()
    }

    fn append(path: &Path, lines: &[&str]) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    const STARTED: &str = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"T"}}"#;
    const FAILED: &str = r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"T","error":{"message":"Selected model is at capacity.","codex_error_info":"server_overloaded"}}}"#;
    const DONE: &str =
        r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"T","error":null}}"#;

    fn line(template: &str, turn: &str) -> String {
        template.replace("\"T\"", &format!("\"{turn}\""))
    }

    fn watch_of(record: &Path) -> WatchKey {
        WatchKey {
            dir: record.parent().unwrap().to_path_buf(),
            recursive: false,
        }
    }

    /// What the record's watch reports when `record` changes.
    fn touched(d: &mut Driver, record: &Path, now: u64) -> Vec<Act> {
        d.changed(
            RecordEvent::Changed {
                watch: watch_of(record),
                path: record.to_path_buf(),
            },
            now,
        )
    }

    fn driver() -> Driver {
        Driver::new(PathBuf::from("/"), PathBuf::from("/nonexistent-home"))
    }

    /// The nudge history recorded in `dir`.
    fn nudged(dir: &Path) -> Vec<crate::cli::nudge_log::Record> {
        crate::cli::nudge_log::read(dir)
    }

    fn dispatches(acts: &[Act]) -> Vec<(&AttemptRef, &str)> {
        acts.iter()
            .filter_map(|a| match a {
                Act::Dispatch {
                    attempt, target, ..
                } => Some((attempt, target.as_str())),
                _ => None,
            })
            .collect()
    }

    /// The incident: a failed Codex turn in the record, an obligated agent
    /// with nothing waiting, and no transport enabled. Left to a person, latched,
    /// until a person's turn appears in the same record.
    #[test]
    fn a_recorded_failure_with_no_transport_is_told_once_and_a_person_ends_it() {
        // Escalation, which needs no transport, is how this reads the record.
        enable(Tool::Codex, None);
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        let f = || {
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )]
        };

        let acts = d.reconcile(f(), 100);
        assert!(acts.contains(&Act::Watch(watch_of(&rollout))), "{acts:?}");
        assert!(
            waiting_for_you(dir.path())
                .is_some_and(|t| t.contains("server_overloaded") && t.contains("no way to resume")),
            "{acts:?}"
        );
        assert_eq!(load(dir.path()).unwrap().state, State::Escalated);
        assert!(
            d.reconcile(f(), 200).is_empty(),
            "told once, and nothing re-read"
        );

        append(&rollout, &[&line(STARTED, "t2")]);
        assert!(touched(&mut d, &rollout, 300).is_empty());
        assert_eq!(
            load(dir.path()).unwrap().state,
            State::Closed,
            "a person's turn ends it"
        );
        assert_eq!(waiting_for_you(dir.path()), None);
    }

    /// A nudge sent before a newer clank was installed is still answered
    /// for afterwards: the monitor that sent it records what became of
    /// it, so the monitor that follows does not send it again. That is
    /// all it records. It claims and sends nothing new, and what its
    /// agents' records do next is left for its successor to read.
    #[test]
    fn a_stale_monitor_records_the_nudge_it_sent_and_sends_no_other() {
        use crate::upgrade::Standing;
        use crate::upgrade::tests::{AsProcess, Installed};
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let installed = Installed::current();
        let authority = installed.authority();
        let _as = AsProcess::of(&authority);
        let facts = || {
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )]
        };
        let mut d = driver();
        d.reconcile(facts(), 0);
        let acts = d.due(60, |_, _| Gate::Go);
        let sent = dispatches(&acts);
        let [(attempt, "t1")] = sent.as_slice() else {
            panic!("{acts:?}")
        };
        let attempt = (*attempt).clone();
        let recorded = || {
            let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .filter(|e| e.path() != rollout)
                .map(|e| {
                    (
                        e.file_name().to_string_lossy().into_owned(),
                        std::fs::read(e.path()).unwrap_or_default(),
                    )
                })
                .collect();
            files.sort();
            files
        };
        let other = tempfile::tempdir().unwrap();
        let record = other.path().join("rollout.jsonl");
        append(&record, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let other_facts = codex_facts(other.path(), &record, "session-two", true, false);
        let other_state = crate::agent_store::state::path(other.path());
        let bound = std::fs::read(&other_state).unwrap();

        installed.replace(1);
        assert!(
            matches!(authority.look(), Standing::Quiescing { in_flight: 1, .. }),
            "the nudge in flight holds the monitor: {:?}",
            authority.standing()
        );
        d.answer(
            &label(),
            &attempt,
            Answer::Submitted {
                started: Some("t2".into()),
            },
            61,
        );
        assert_eq!(
            load(dir.path()).unwrap().attempts[0].disposition,
            Disposition::Submitted,
            "what became of the nudge was not recorded"
        );
        assert!(matches!(authority.standing(), Standing::Replaceable { .. }));

        let settled = recorded();
        append(&rollout, &[&line(STARTED, "t2")]);
        touched(&mut d, &rollout, 62);
        append(&rollout, &[&line(DONE, "t2")]);
        touched(&mut d, &rollout, 90);
        let acts = d.due(90 + IDLE_WAITS[1], |_, _| Gate::Go);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        assert_eq!(recorded(), settled, "nothing after the answer is written");

        // A monitor stale before it ever looked claims and sends nothing.
        let mut late = driver();
        late.reconcile(vec![other_facts], 0);
        let acts = late.due(60, |_, _| Gate::Go);
        assert!(
            dispatches(&acts).is_empty(),
            "a stale monitor nudged: {acts:?}"
        );
        assert_eq!(
            std::fs::read_dir(other.path()).unwrap().count(),
            2,
            "only the agent's own record and its binding are there"
        );
        assert_eq!(
            std::fs::read(&other_state).unwrap(),
            bound,
            "nothing claimed"
        );
    }

    /// With a transport enabled: the deadline dispatches against the failed
    /// turn, the attempt's turn is attributed by the id the transport
    /// returned, and its completion closes the episode.
    #[test]
    fn an_enabled_transport_retries_the_failed_turn_and_its_success_closes_it() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        let acts = d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        assert_eq!(acts, [Act::Watch(watch_of(&rollout))]);
        assert_eq!(d.next_due(), Some(60));
        assert!(d.due(59, |_, _| Gate::Go).is_empty());
        let acts = d.due(60, |_, _| Gate::Go);
        let sent = dispatches(&acts);
        let [(attempt, "t1")] = sent.as_slice() else {
            panic!("{acts:?}")
        };
        let attempt = (*attempt).clone();
        assert_eq!(
            load(dir.path()).unwrap().attempts[0].disposition,
            Disposition::Claimed,
            "claimed on disk before the transport ran"
        );
        d.answer(
            &label(),
            &attempt,
            Answer::Submitted {
                started: Some("t2".into()),
            },
            61,
        );
        append(&rollout, &[&line(STARTED, "t2")]);
        touched(&mut d, &rollout, 62);
        assert_eq!(load(dir.path()).unwrap().state, State::Running);
        append(&rollout, &[&line(DONE, "t2")]);
        touched(&mut d, &rollout, 90);
        let after = load(dir.path()).unwrap();
        assert_eq!(
            (
                after.opened_by.as_str(),
                after.class.as_str(),
                after.state,
                after.attempts.len()
            ),
            ("t1", IDLE, State::Waiting, 1),
            "recovered: the turn it started ended with work still owed, so the same \
             episode goes on as an idle agent's, its attempt spent"
        );
        assert_eq!(d.next_due(), Some(90 + IDLE_WAITS[1]));
    }

    /// A due attempt reads what the record gained since its last event
    /// before deciding: a person's turn appended without a watch event
    /// still stops the dispatch.
    #[test]
    fn a_due_attempt_reads_the_record_first() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        append(&rollout, &[&line(STARTED, "t2")]);
        assert!(d.due(60, |_, _| Gate::Go).is_empty());
        assert_eq!(load(dir.path()).unwrap().state, State::Closed);
    }

    #[test]
    fn a_due_attempt_asks_the_gate_about_the_agent_now() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        for (gate, after, looks_again) in [
            (Gate::Hold, Some(State::Waiting), None),
            (Gate::SessionChanged, None, None),
            (Gate::AutoOff, Some(State::Waiting), None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let rollout = dir.path().join("rollout.jsonl");
            append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
            let mut d = driver();
            d.reconcile(
                vec![codex_facts(
                    dir.path(),
                    &rollout,
                    "session-one",
                    true,
                    false,
                )],
                0,
            );
            let acts = d.due(60, |author, session| {
                assert_eq!((author, session), (&label(), "session-one"));
                gate
            });
            assert!(dispatches(&acts).is_empty(), "{gate:?}");
            assert_eq!(load(dir.path()).map(|e| e.state), after, "{gate:?}");
            if gate == Gate::Hold {
                assert_eq!(
                    crate::cli::agent_state::load(dir.path())
                        .unwrap()
                        .owed
                        .map(|o| o.case),
                    Some(crate::cli::agent_state::Case::Recovering),
                    "recovering: its episode waits for the hold to move"
                );
            }
            assert_eq!(
                d.next_due(),
                looks_again,
                "{gate:?}: no answer of the gate is looked at again on a clock"
            );
        }
    }

    #[test]
    fn a_deliverer_obligation_or_session_change_forgets_the_episode_and_its_watch() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        for end in ["deliverer", "obligation", "session"] {
            let dir = tempfile::tempdir().unwrap();
            let rollout = dir.path().join("rollout.jsonl");
            append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
            let mut d = driver();
            d.reconcile(
                vec![codex_facts(
                    dir.path(),
                    &rollout,
                    "session-one",
                    true,
                    false,
                )],
                0,
            );
            let f = match end {
                "deliverer" => codex_facts(dir.path(), &rollout, "session-one", true, true),
                "obligation" => codex_facts(dir.path(), &rollout, "session-one", false, false),
                _ => codex_facts(dir.path(), &rollout, "session-two", false, false),
            };
            let acts = d.reconcile(vec![f], 30);
            assert_eq!(acts, [Act::Unwatch(watch_of(&rollout))], "{end}");
            assert_eq!(load(dir.path()), None, "{end}");
            assert_eq!(d.next_due(), None, "{end}");
        }
    }

    #[test]
    fn a_monitor_restarted_mid_attempt_escalates_rather_than_replaying() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let f = || {
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )]
        };
        {
            let mut d = driver();
            d.reconcile(f(), 0);
            assert_eq!(dispatches(&d.due(60, |_, _| Gate::Go)).len(), 1);
        }
        let mut d = driver();
        let acts = d.reconcile(f(), 500);
        assert!(waiting_for_you(dir.path()).is_some(), "{acts:?}");
        let ep = load(dir.path()).unwrap();
        assert_eq!(ep.state, State::Escalated);
        assert_eq!(ep.attempts[0].disposition, Disposition::Indeterminate);
        let acts = d.due(10_000, |_, _| Gate::Go);
        assert!(dispatches(&acts).is_empty(), "never dispatched again");
        assert!(
            matches!(&nudged(dir.path())[..], [r] if matches!(r.outcome,
                crate::cli::nudge_log::Outcome::Indeterminate { .. })),
            "the attempt it knew of is history, once: {acts:?}"
        );
        assert!(
            !pending_path(dir.path()).exists(),
            "and nothing is left pending"
        );
        assert_eq!(d.next_due(), None);
    }

    /// What happened while no monitor ran is read in order on the next
    /// arm: a submitted attempt that started and failed is a spent attempt
    /// and the next one is due, not a lost transition.
    #[test]
    fn a_restarted_monitor_follows_what_the_record_gained_meanwhile() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let f = || {
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )]
        };
        {
            let mut d = driver();
            d.reconcile(f(), 0);
            let acts = d.due(60, |_, _| Gate::Go);
            let attempt = dispatches(&acts)[0].0.clone();
            d.answer(
                &label(),
                &attempt,
                Answer::Submitted {
                    started: Some("a1".into()),
                },
                61,
            );
        }
        append(&rollout, &[&line(STARTED, "a1"), &line(FAILED, "a1")]);
        let mut d = driver();
        assert!(
            d.reconcile(f(), 100)
                .iter()
                .all(|a| matches!(a, Act::Watch(_)))
        );
        let ep = load(dir.path()).unwrap();
        assert_eq!((ep.state, ep.failed_turn.as_str()), (State::Waiting, "a1"));
        let acts = d.due(ep.wait.at().unwrap(), |_, _| Gate::Go);
        assert!(
            matches!(dispatches(&acts).as_slice(), [(a, "a1")] if a.n == 2),
            "{acts:?}"
        );
    }

    /// A turn whose start lies further back than the first window is still
    /// found: the window widens until it is.
    #[test]
    fn a_long_turn_is_read_back_to_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let filler = format!(r#"{{"type":"tool","out":"{}"}}"#, "x".repeat(1024));
        let mut lines = vec![r#"{"type":"turn_started","turn_number":4}"#.to_string()];
        lines.extend(std::iter::repeat_n(filler, 400));
        lines.push(r#"{"type":"turn_ended","outcome":"error"}"#.into());
        append(
            &events,
            &lines.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert!(std::fs::metadata(&events).unwrap().len() > BOOTSTRAP_WINDOWS[0]);
        let (_, _, s) = bootstrap(&events, Tool::Grok, "s1").unwrap();
        assert_eq!(
            s.latest().map(|t| (t.id.as_str(), &t.outcome)),
            Some(("4", &Outcome::Failed("unknown".into())))
        );
    }

    /// Nothing is dispatched unless its claim is on disk first; a disk that
    /// keeps failing is tried again only once the agent's state moves, not
    /// by the clock nor by a fold that moved nothing of it; and once it
    /// works again the attempt is claimed and sent exactly once.
    #[test]
    fn a_claim_that_cannot_be_stored_dispatches_nothing_and_waits_to_retry() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        let blocked = block_storage(dir.path());
        assert!(d.due(60, |_, _| Gate::Go).is_empty());
        assert_eq!(
            d.next_due(),
            Some(60 + REPORT_WITHIN),
            "only its report is scheduled"
        );
        assert!(refold(&mut d, dir.path(), &rollout, 61).is_empty());
        assert_eq!(
            d.next_due(),
            Some(60 + REPORT_WITHIN),
            "a fold retries nothing"
        );
        assert!(d.due(61, |_, _| Gate::Go).is_empty());
        assert_eq!(load(dir.path()).unwrap().attempts, [], "nothing claimed");

        unblock_storage(blocked, dir.path());
        refold(&mut d, dir.path(), &rollout, 62);
        assert_eq!(
            d.next_due(),
            Some(60),
            "the repair leaves its deadline passed"
        );
        let acts = d.due(62, |_, _| Gate::Go);
        assert_eq!(dispatches(&acts).len(), 1, "{acts:?}");
        assert_eq!(load(dir.path()).unwrap().attempts.len(), 1);
        assert!(dispatches(&d.due(63, |_, _| Gate::Go)).is_empty());
    }

    /// A Codex rollout written after the agent was armed is found from the
    /// watch on its sessions root by its name, with no scan.
    #[test]
    fn a_rollout_created_after_arming_is_found_by_its_watch() {
        // Escalation, which needs no transport, is how this reads the record.
        enable(Tool::Codex, None);
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".codex/sessions");
        std::fs::create_dir_all(&root).unwrap();
        let mut d = Driver::new(PathBuf::from("/"), home.path().to_path_buf());
        let session: clank_core::agent_config::Session =
            serde_json::from_value(serde_json::json!({
                "id": "session-one", "tool": "codex", "updated_at": "2026-10-06T00:00:00Z",
            }))
            .unwrap();
        crate::agent_store::state::tests::bind_session(home.path(), &session);
        let f = Facts {
            author: label(),
            agent_dir: home.path().to_path_buf(),
            session,
            auto: true,
            ledger: crate::cli::ledger::Ledger::owing_if(true),
            role: "master".into(),
            work: vec!["continue plan=p".into()],
            blind_nudge: None,
            stall: None,
            attended: false,
            blocked_on: None,
            asking: false,
            projection: Default::default(),
        };
        let watch = WatchKey {
            dir: root.clone(),
            recursive: true,
        };
        assert_eq!(d.reconcile(vec![f.clone()], 0), [Act::Watch(watch.clone())]);
        assert!(
            d.reconcile(vec![f], 1).is_empty(),
            "a fold looks at nothing"
        );

        let day = root.join("2026/10/06");
        std::fs::create_dir_all(&day).unwrap();
        let other = day.join("rollout-2026-10-06T00-00-00-session-two.jsonl");
        append(&other, &[&line(STARTED, "x"), &line(FAILED, "x")]);
        let changed = |path: &Path| RecordEvent::Changed {
            watch: watch.clone(),
            path: path.to_path_buf(),
        };
        assert!(
            d.changed(changed(&other), 2).is_empty(),
            "another session's rollout"
        );
        let rollout = day.join("rollout-2026-10-06T00-00-01-session-one.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let acts = d.changed(changed(&rollout), 3);
        assert!(waiting_for_you(home.path()).is_some(), "{acts:?}");
        assert!(acts.contains(&Act::Unwatch(watch)), "{acts:?}");
        assert!(acts.contains(&Act::Watch(watch_of(&rollout))), "{acts:?}");
    }

    /// A fold reads nothing: a record that appears is read when its watch
    /// says so.
    #[test]
    fn a_record_is_read_on_its_watch_not_on_a_fold() {
        // Escalation, which needs no transport, is how this reads the record.
        enable(Tool::Codex, None);
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        let mut d = driver();
        let f = || {
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )]
        };
        assert_eq!(d.reconcile(f(), 0), [Act::Watch(watch_of(&rollout))]);
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        assert!(d.reconcile(f(), 1).is_empty());
        touched(&mut d, &rollout, 2);
        assert!(waiting_for_you(dir.path()).is_some());
    }

    /// The same session's record moving to another file is followed.
    #[test]
    fn a_new_record_for_the_same_session_is_read() {
        // Escalation, which needs no transport, is how this reads the record.
        enable(Tool::Codex, None);
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.jsonl");
        let second = dir.path().join("second.jsonl");
        append(&first, &[&line(STARTED, "t1"), &line(DONE, "t1")]);
        append(&second, &[&line(STARTED, "t2"), &line(FAILED, "t2")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(dir.path(), &first, "session-one", true, false)],
            0,
        );
        assert_eq!(waiting_for_you(dir.path()), None);
        let acts = d.reconcile(
            vec![codex_facts(dir.path(), &second, "session-one", true, false)],
            1,
        );
        assert!(waiting_for_you(dir.path()).is_some(), "{acts:?}");
    }

    /// Armed in the middle of a turn whose start is further back than the
    /// first window: the turn is read as running, and its end, when it
    /// comes, is that turn's failure.
    #[test]
    fn a_turn_running_when_armed_is_followed_to_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("chat_history.jsonl");
        let events = dir.path().join("events.jsonl");
        let filler = format!(r#"{{"type":"tool","out":"{}"}}"#, "x".repeat(1024));
        let mut lines = vec![r#"{"type":"turn_started","turn_number":4}"#.to_string()];
        lines.extend(std::iter::repeat_n(filler, 400));
        append(
            &events,
            &lines.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let (_, _, s) = bootstrap(&events, Tool::Grok, "session-one").unwrap();
        assert_eq!(
            s.latest().map(|t| (t.id.as_str(), &t.outcome)),
            Some(("4", &Outcome::Running))
        );
        let mut d = driver();
        let acts = d.reconcile(
            vec![facts(
                "grok",
                dir.path(),
                &history,
                "session-one",
                true,
                false,
            )],
            0,
        );
        assert_eq!(acts, [Act::Watch(watch_of(&events))]);
        append(&events, &[r#"{"type":"turn_ended","outcome":"error"}"#]);
        let acts = touched(&mut d, &events, 5);
        assert!(waiting_for_you(dir.path()).is_some(), "{acts:?}");
    }

    /// A deadline whose record cannot be read dispatches nothing from what
    /// was read before. No clock looks at it again: status says why nothing
    /// is sent, and the record's return is what decides it again.
    #[test]
    fn a_due_attempt_on_an_unreadable_record_dispatches_nothing() {
        use crate::cli::agent_state::{Case, HandsOff};
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        std::fs::remove_file(&rollout).unwrap();
        let acts = d.due(60, |_, _| Gate::Go);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        assert_eq!(d.next_due(), None, "no clock looks at it again");
        assert_eq!(
            case_of(dir.path()),
            Some(Case::HandsOff(HandsOff::BlindNudgeOff))
        );
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        touched(&mut d, &rollout, 61);
        assert_eq!(d.next_due(), Some(0), "its return asks the gate");
        assert_eq!(dispatches(&d.due(61, |_, _| Gate::Go)).len(), 1);
    }

    #[test]
    fn a_helpers_reply_is_applied_to_its_own_attempt_only() {
        enable(Tool::Codex, Some(Transport::Helper));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        d.due(60, |_, _| Gate::Go);
        let codex = label();
        for (session, opened_by) in [("session-other", "t1"), ("session-one", "t0")] {
            d.answered(
                &codex,
                Reply {
                    session: session.into(),
                    opened_by: opened_by.into(),
                    n: 1,
                    answer: ReplyAnswer::Submitted,
                    started: None,
                },
                61,
            );
            assert_eq!(
                load(dir.path()).unwrap().attempts[0].disposition,
                Disposition::Claimed,
                "{session} {opened_by}"
            );
        }
        d.answered(
            &codex,
            Reply {
                session: "session-one".into(),
                opened_by: "t1".into(),
                n: 1,
                answer: ReplyAnswer::Submitted,
                started: None,
            },
            62,
        );
        assert_eq!(
            load(dir.path()).unwrap().attempts[0].disposition,
            Disposition::Submitted
        );
    }

    #[test]
    fn with_auto_mode_off_a_failure_waits_with_no_deadline() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        let mut f = codex_facts(dir.path(), &rollout, "session-one", true, false);
        f.auto = false;
        let acts = d.reconcile(vec![f], 0);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        assert_eq!(d.next_due(), None, "nothing is scheduled");
        assert_eq!(
            crate::cli::agent_state::load(dir.path())
                .unwrap()
                .owed
                .map(|o| o.case),
            Some(crate::cli::agent_state::Case::HandsOff(
                crate::cli::agent_state::HandsOff::AutoOff
            ))
        );
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            10,
        );
        let opened = load(dir.path()).unwrap();
        assert_eq!(
            (opened.state, d.next_due()),
            (State::Waiting, opened.wait.at()),
            "auto back on opens it on its own first window"
        );
        assert!(opened.wait.at().is_some_and(|at| at > 10));
    }

    /// A record replaced under the reader is read again from scratch, not
    /// appended to what it said before.
    #[test]
    fn a_replaced_record_is_read_afresh() {
        // Escalation, which needs no transport, is how this reads the record.
        enable(Tool::Codex, None);
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        assert!(waiting_for_you(dir.path()).is_some());
        std::fs::write(&rollout, format!("{}\n", line(STARTED, "t9"))).unwrap();
        touched(&mut d, &rollout, 10);
        assert_eq!(load(dir.path()).unwrap().state, State::Closed);
    }

    /// What a replaced record says is all there is: a turn it shows
    /// running is running, whatever the old record said of it.
    #[test]
    fn a_replaced_record_overrides_what_was_read_before() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        std::fs::write(&rollout, format!("{}\n", line(STARTED, "t1"))).unwrap();
        touched(&mut d, &rollout, 10);
        assert!(dispatches(&d.due(60, |_, _| Gate::Go)).is_empty());
    }

    /// An OpenCode agent's directory is watched before its plugin's first
    /// report creates the record, so that report is read.
    #[test]
    fn an_opencode_record_is_watched_before_its_first_report() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = driver();
        let record = observed_path(dir.path());
        let acts = d.reconcile(
            vec![facts(
                "opencode",
                dir.path(),
                &record,
                "session-one",
                true,
                false,
            )],
            0,
        );
        assert_eq!(acts, [Act::Watch(watch_of(&record))]);
        observe(
            dir.path(),
            &serde_json::json!({"session":"session-one","turn":"started","id":"m1"}),
        )
        .unwrap();
        observe(dir.path(), &serde_json::json!({"session":"session-zzz","turn":"failed","id":"m0","class":"billing_error"})).unwrap();
        assert!(
            touched(&mut d, &record, 1).is_empty(),
            "another session's failure"
        );
        observe(dir.path(), &serde_json::json!({"session":"session-one","turn":"failed","id":"m1","class":"billing_error"})).unwrap();
        let acts = touched(&mut d, &record, 2);
        assert!(waiting_for_you(dir.path()).is_some(), "{acts:?}");
    }

    /// `e`, as an episode of the session bound in `dir`.
    fn bound_in(dir: &Path, e: Option<Episode>) -> Option<Episode> {
        const SESSION: &str = "session-one";
        crate::agent_store::state::tests::bind(dir, Tool::Codex, SESSION);
        e.map(|e| Episode {
            session: SESSION.into(),
            bound: e.bound.map(|b| Bound {
                session: SESSION.into(),
                ..b
            }),
            ..e
        })
    }

    #[test]
    fn only_an_escalated_episode_is_waiting_for_a_person() {
        let dir = tempfile::tempdir().unwrap();
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let waiting = bound_in(dir.path(), decide(None, &s, &ctx(0, HELPER, None)).0);
        store(dir.path(), waiting.as_ref()).unwrap();
        assert_eq!(waiting_for_you(dir.path()), None, "still being retried");
        let s = snap([started("t1"), failed("t1", "billing_error")]);
        let escalated = bound_in(dir.path(), decide(None, &s, &ctx(0, HELPER, None)).0);
        store(dir.path(), escalated.as_ref()).unwrap();
        assert!(waiting_for_you(dir.path()).is_some_and(|t| t.contains("billing_error")));
    }

    #[test]
    fn an_episode_survives_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let s = snap([started("t1"), failed("t1", "server_error")]);
        let ep = bound_in(dir.path(), decide(None, &s, &ctx(0, HELPER, None)).0);
        store(dir.path(), ep.as_ref()).unwrap();
        assert_eq!(load(dir.path()), ep);
        store(dir.path(), None).unwrap();
        assert_eq!(load(dir.path()), None);
        store(dir.path(), None).unwrap();
    }

    /// A watch reports itself once set up, so what changed while it was
    /// being set up is read, then each change under it, by the path that
    /// changed.
    #[tokio::test]
    async fn a_watch_reports_what_changes_under_it() {
        let dir = tempfile::tempdir().unwrap();
        let record = dunce::canonicalize(dir.path())
            .unwrap()
            .join("rollout.jsonl");
        append(&record, &["{}"]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let watch = RecordWatch::spawn(tx);
        let key = watch_of(&record);
        watch.watch(key.clone());
        let within = std::time::Duration::from_secs(10);
        let mut next = async || {
            tokio::time::timeout(within, rx.recv())
                .await
                .unwrap()
                .unwrap()
        };
        assert_eq!(
            next().await,
            RecordEvent::Changed {
                watch: key.clone(),
                path: key.dir.clone()
            }
        );
        append(&record, &["{}", "{}"]);
        assert_eq!(
            next().await,
            RecordEvent::Changed {
                watch: key.clone(),
                path: record.clone()
            }
        );

        watch.unwatch(key);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        while rx.try_recv().is_ok() {}
        append(&record, &["{}"]);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(rx.try_recv().is_err(), "an unwatched record is quiet");
    }

    /// A backend the test drives: it counts installs, can refuse one, can
    /// act while one is being set up, and can fail an installed watch.
    type Shared<T> = std::sync::Arc<std::sync::Mutex<T>>;
    type Handler = Box<dyn FnMut(notify::Result<notify::Event>) + Send>;
    type During = Box<dyn FnMut(&Path) + Send>;

    #[derive(Clone, Default)]
    struct Fake {
        installs: Shared<Vec<PathBuf>>,
        refuse: Shared<Option<PathBuf>>,
        during: Shared<Option<During>>,
        handler: Shared<Option<Handler>>,
    }

    struct FakeBackend(Fake);

    impl notify::Watcher for FakeBackend {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            Err(notify::Error::generic("made by Fake::spawn"))
        }
        fn watch(&mut self, path: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
            if let Some(during) = self.0.during.lock().unwrap().as_mut() {
                during(path);
            }
            if self.0.refuse.lock().unwrap().as_deref() == Some(path) {
                return Err(notify::Error::path_not_found().add_path(path.to_path_buf()));
            }
            self.0.installs.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }
        fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
            Ok(())
        }
        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    impl Fake {
        fn spawn(&self, tx: tokio::sync::mpsc::UnboundedSender<RecordEvent>) -> RecordWatch {
            let fake = self.clone();
            RecordWatch::spawn_with(tx, move |handler, _| {
                *fake.handler.lock().unwrap() = Some(handler);
                Ok(Box::new(FakeBackend(fake)) as Backend)
            })
        }

        fn lose(&self, dir: &Path) {
            let err = notify::Error::generic("backend lost it").add_path(dir.to_path_buf());
            (self.handler.lock().unwrap().as_mut().unwrap())(Err(err));
        }

        fn installs(&self) -> usize {
            self.installs.lock().unwrap().len()
        }

        fn deliver(&self, res: notify::Result<notify::Event>) {
            (self.handler.lock().unwrap().as_mut().unwrap())(res);
        }
    }

    /// A pass reading a record is not a change to it, or each read would
    /// schedule the next. A rescan names nothing, so every installed watch
    /// is read again: a change it stands for is not lost.
    #[tokio::test]
    async fn reads_are_not_changes_and_a_rescan_rereads_every_watch() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let fake = Fake::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let watch = fake.spawn(tx);
        let keys: Vec<WatchKey> = [&one, &two]
            .iter()
            .map(|d| WatchKey {
                dir: d.path().to_path_buf(),
                recursive: false,
            })
            .collect();
        for key in &keys {
            watch.watch(key.clone());
            assert_eq!(
                next_event(&mut rx).await,
                RecordEvent::Changed {
                    watch: key.clone(),
                    path: key.dir.clone()
                },
                "set up"
            );
        }
        let record = dunce::canonicalize(one.path())
            .unwrap()
            .join("rollout.jsonl");
        fake.deliver(crate::fs_notice::tests::opened(&record));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(rx.try_recv().is_err(), "a read is not a change");

        fake.deliver(Ok(notify::Event::new(notify::EventKind::Any)));
        let mut reread = vec![next_event(&mut rx).await, next_event(&mut rx).await];
        reread.sort_by_key(|e| format!("{e:?}"));
        let mut want: Vec<_> = keys
            .iter()
            .map(|key| RecordEvent::Changed {
                watch: key.clone(),
                path: key.dir.clone(),
            })
            .collect();
        want.sort_by_key(|e| format!("{e:?}"));
        assert_eq!(reread, want);
    }

    fn forward(watch: &RecordWatch, acts: &[Act]) {
        for act in acts {
            match act {
                Act::Watch(k) => watch.watch(k.clone()),
                Act::Unwatch(k) => watch.unwatch(k.clone()),
                _ => {}
            }
        }
    }

    async fn next_event(rx: &mut tokio::sync::mpsc::UnboundedReceiver<RecordEvent>) -> RecordEvent {
        tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn a_watch_that_cannot_be_installed_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        *fake.refuse.lock().unwrap() = Some(dir.path().to_path_buf());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let watch = fake.spawn(tx);
        let key = WatchKey {
            dir: dir.path().to_path_buf(),
            recursive: false,
        };
        watch.watch(key.clone());
        assert_eq!(
            next_event(&mut rx).await,
            RecordEvent::Failed { watch: key }
        );
    }

    /// A watch the backend loses after it was installed is installed again,
    /// once, by the next fold, for every agent sharing it, and reports
    /// itself so what changed meanwhile is read. Not before that fold: a
    /// backend that keeps failing is not retried in a loop.
    #[tokio::test]
    async fn a_lost_watch_is_installed_again_once_for_all_who_share_it() {
        // Escalation, which needs no transport, is how this reads the record.
        enable(Tool::Codex, None);
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one.jsonl"), dir.path().join("two.jsonl"));
        append(&one, &[&line(STARTED, "a")]);
        append(&two, &[&line(STARTED, "b")]);
        let agent = |name: &str, record: &Path| Facts {
            author: clank_core::ids::AgentLabel::parse(name).unwrap(),
            ..codex_facts(&dir.path().join(name), record, "session-one", true, false)
        };
        for name in ["first", "second"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let both = || vec![agent("first", &one), agent("second", &two)];
        let fake = Fake::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let watch = fake.spawn(tx);
        let mut d = driver();
        let key = watch_of(&one);

        let acts = d.reconcile(both(), 0);
        assert_eq!(acts, [Act::Watch(key.clone())], "one watch for both");
        forward(&watch, &acts);
        let setup = next_event(&mut rx).await;
        assert!(d.changed(setup, 1).is_empty());
        assert_eq!(fake.installs(), 1);

        fake.lose(&key.dir);
        let lost = next_event(&mut rx).await;
        assert_eq!(lost, RecordEvent::Failed { watch: key.clone() });
        assert!(d.changed(lost, 2).is_empty(), "not again until a fold");

        append(&one, &[&line(FAILED, "a")]);
        let acts = d.reconcile(both(), 3);
        assert_eq!(acts, [Act::Watch(key.clone())], "installed again, once");
        forward(&watch, &acts);
        let setup = next_event(&mut rx).await;
        assert_eq!(
            setup,
            RecordEvent::Changed {
                watch: key.clone(),
                path: key.dir.clone()
            }
        );
        assert_eq!(fake.installs(), 2);
        let acts = d.changed(setup, 4);
        assert!(
            waiting_for_you(&dir.path().join("first")).is_some(),
            "what changed meanwhile is read: {acts:?}"
        );

        assert!(
            d.reconcile(vec![agent("second", &two)], 5).is_empty(),
            "still shared"
        );
        assert_eq!(d.reconcile(vec![], 6), [Act::Unwatch(key)]);
    }

    /// A Codex rollout written and gone quiet while its sessions root was
    /// still being watched for is found when that watch comes up.
    #[tokio::test]
    async fn a_rollout_written_while_its_watch_was_set_up_is_found() {
        // Escalation, which needs no transport, is how this reads the record.
        enable(Tool::Codex, None);
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".codex/sessions");
        std::fs::create_dir_all(&root).unwrap();
        let rollout = root.join("2026/10/06/rollout-2026-10-06T00-00-01-session-one.jsonl");
        let fake = Fake::default();
        let written = rollout.clone();
        *fake.during.lock().unwrap() = Some(Box::new(move |_: &Path| {
            std::fs::create_dir_all(written.parent().unwrap()).unwrap();
            append(&written, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        }));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let watch = fake.spawn(tx);
        let mut d = Driver::new(PathBuf::from("/"), home.path().to_path_buf());
        let session: clank_core::agent_config::Session =
            serde_json::from_value(serde_json::json!({
                "id": "session-one", "tool": "codex", "updated_at": "2026-10-06T00:00:00Z",
            }))
            .unwrap();
        crate::agent_store::state::tests::bind_session(home.path(), &session);
        let f = Facts {
            author: label(),
            agent_dir: home.path().to_path_buf(),
            session,
            auto: true,
            ledger: crate::cli::ledger::Ledger::owing_if(true),
            role: "master".into(),
            work: vec!["continue plan=p".into()],
            blind_nudge: None,
            stall: None,
            attended: false,
            blocked_on: None,
            asking: false,
            projection: Default::default(),
        };
        let acts = d.reconcile(vec![f], 0);
        forward(&watch, &acts);
        let setup = next_event(&mut rx).await;
        let acts = d.changed(setup, 1);
        assert!(waiting_for_you(home.path()).is_some(), "{acts:?}");
        assert!(acts.contains(&Act::Watch(watch_of(&rollout))), "{acts:?}");
    }

    /// Make the agent's state unwritable, reads still working, until
    /// [`unblock_storage`].
    fn block_storage(dir: &Path) -> crate::agent_store::state::tests::Unwritable {
        crate::agent_store::state::tests::unwritable(dir)
    }

    /// Storage works again, and `state.json` is no longer as the failure
    /// left it, as a repair leaves it.
    fn unblock_storage(blocked: crate::agent_store::state::tests::Unwritable, dir: &Path) {
        drop(blocked);
        moved(dir);
    }

    /// `dir`'s `state.json` written again, as any writer's change of it is.
    fn moved(dir: &Path) {
        static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let at = std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(
                WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            );
        std::fs::File::options()
            .write(true)
            .open(crate::agent_store::state::path(dir))
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    /// The fold a change at the agent's files wakes, of the facts the
    /// standard Codex agent has.
    fn refold(d: &mut Driver, dir: &Path, record: &Path, now: u64) -> Vec<Act> {
        d.reconcile(
            vec![codex_facts(dir, record, "session-one", true, false)],
            now,
        )
    }

    /// Store `issued` as the attempt number's raw value, readable or not.
    fn write_issued(dir: &Path, issued: impl Into<serde_json::Value>) {
        let path = crate::agent_store::state::path(dir);
        let mut raw: serde_json::Value = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| serde_json::json!({"version": 1}));
        raw["issued"] = issued.into();
        std::fs::write(path, raw.to_string()).unwrap();
    }

    /// An agent of `tool` whose turn failed, armed with `transport`, and
    /// the attempt recovery dispatched for it at 60.
    fn dispatched_attempt(
        tool: Tool,
        transport: Transport,
        first: &[&str],
    ) -> (Driver, tempfile::TempDir, PathBuf, AttemptRef, String) {
        enable(tool, Some(transport));
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.jsonl");
        append(&record, first);
        let mut d = driver();
        let name = match tool {
            Tool::Claude => "claude",
            _ => "codex",
        };
        d.reconcile(
            vec![facts(name, dir.path(), &record, "session-one", true, false)],
            0,
        );
        let acts = d.due(60, |_, _| Gate::Go);
        let (attempt, tag) = acts
            .iter()
            .find_map(|a| match a {
                Act::Dispatch { attempt, tag, .. } => Some((attempt.clone(), tag.clone())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{acts:?}"));
        (d, dir, record, attempt, tag)
    }

    fn claude_failed() -> [&'static str; 2] {
        [
            r#"{"type":"user","promptId":"t1","message":{"content":"go"}}"#,
            r#"{"type":"assistant","isApiErrorMessage":true,"error":"overloaded"}"#,
        ]
    }

    fn prompt(id: &str, text: &str) -> String {
        serde_json::json!({"type": "user", "promptId": id, "message": {"content": text}})
            .to_string()
    }

    /// An attempt's answer is its history, once, whatever recovery has
    /// become since. Here the helper's retry was seen starting in the
    /// transcript, so recovery had moved on, before the helper's reply was
    /// read. Its submission is recorded as the helper's report, and nothing
    /// is retried for it.
    #[test]
    fn an_answer_is_history_whatever_recovery_has_become() {
        use crate::cli::nudge_log::{Outcome, Trigger};
        let (mut d, dir, record, attempt, tag) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        append(&record, &[&prompt("p9", &wake_text(&tag))]);
        touched(&mut d, &record, 62);
        assert_ne!(load(dir.path()).unwrap().state, State::Dispatched);
        let acts = d.answer(&label(), &attempt, Answer::Submitted { started: None }, 63);
        let recorded = nudged(dir.path());
        assert_eq!(recorded.len(), 1, "{acts:?}");
        assert_eq!(recorded[0].outcome, Outcome::Reported);
        assert_eq!(
            recorded[0].trigger,
            Trigger::Retry {
                class: "overloaded".into(),
                attempt: 1,
                of: retries("overloaded").len() as u32
            }
        );
        assert_eq!(recorded[0].text, wake_text(&tag));
        assert!(dispatches(&acts).is_empty(), "nothing is retried");
        d.answer(&label(), &attempt, Answer::Submitted { started: None }, 64);
        assert_eq!(nudged(dir.path()).len(), 1, "once");

        let (mut d, codex, _record, attempt, _) = dispatched_attempt(
            Tool::Codex,
            Transport::CodexStart,
            &[&line(STARTED, "t1"), &line(FAILED, "t1")],
        );
        d.answer(&label(), &attempt, Answer::Submitted { started: None }, 61);
        assert_eq!(
            nudged(codex.path())[0].outcome,
            Outcome::Submitted,
            "Codex's own answer"
        );
    }

    /// An answer that arrives after a different failure replaced the
    /// episode keeps its own attempt's failure and text.
    #[test]
    fn a_replaced_episode_leaves_its_attempt_its_own_history() {
        let (mut d, dir, record, attempt, tag) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        append(
            &record,
            &[
                &prompt("p9", &wake_text(&tag)),
                &prompt("p10", "something else"),
                r#"{"type":"assistant","isApiErrorMessage":true,"error":"rate_limit"}"#,
            ],
        );
        touched(&mut d, &record, 62);
        assert_eq!(load(dir.path()).unwrap().class, "rate_limit");
        let acts = d.answer(&label(), &attempt, Answer::Indeterminate, 63);
        let recorded = nudged(dir.path());
        assert_eq!(recorded.len(), 1, "{acts:?}");
        assert!(matches!(
            &recorded[0].trigger,
            crate::cli::nudge_log::Trigger::Retry { class, .. } if class == "overloaded"
        ));
        assert_eq!(recorded[0].text, wake_text(&tag));
    }

    /// An attempt whose retry was seen starting, then finishing, with no
    /// answer ever coming, is settled as uncertain at its own deadline,
    /// though recovery has nothing left due; then nothing is pending.
    #[test]
    fn a_started_attempt_no_one_answered_is_settled_at_its_own_deadline() {
        let (mut d, dir, record, _, tag) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        append(&record, &[&prompt("p9", &wake_text(&tag))]);
        touched(&mut d, &record, 62);
        assert_ne!(load(dir.path()).unwrap().state, State::Dispatched);
        assert_eq!(d.next_due(), Some(60 + ANSWER_WITHIN), "its own deadline");
        let acts = d.due(60 + ANSWER_WITHIN, |_, _| Gate::Go);
        let recorded = nudged(dir.path());
        assert_eq!(recorded.len(), 1, "{acts:?}");
        assert_eq!(recorded[0].text, wake_text(&tag));
        assert!(dispatches(&acts).is_empty());
        assert!(!pending_path(dir.path()).exists());
        assert_eq!(d.next_due(), None, "nothing idles on a deadline");
    }

    /// An agent taken off the roster mid-attempt still has its attempt
    /// settled, in its own directory, at the attempt's deadline.
    #[test]
    fn an_agent_off_the_roster_still_has_its_attempt_settled() {
        let (mut d, dir, _, attempt, _) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        assert!(pending_path(dir.path()).exists());
        d.reconcile(Vec::new(), 61);
        let acts = d.due(60 + ANSWER_WITHIN, |_, _| Gate::Go);
        assert!(acts.is_empty(), "{acts:?}");
        assert!(matches!(&nudged(dir.path())[..], [record]
                if record.attempt.ends_with(&format!(":{}", attempt.n))),);
        assert!(!pending_path(dir.path()).exists());
        assert_eq!(d.next_due(), None);
    }

    /// A monitor that restarts before the deadline reloads the attempt, and
    /// a helper's reply that reaches it after the restart is recorded as
    /// that attempt's report, with its original failure and text.
    #[test]
    fn a_restart_keeps_the_attempt_for_a_reply_that_comes_after_it() {
        let (d, dir, record, attempt, tag) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        drop(d);
        let mut d = driver();
        d.reconcile(
            vec![facts(
                "claude",
                dir.path(),
                &record,
                "session-one",
                true,
                false,
            )],
            70,
        );
        let acts = d.answered(
            &label(),
            Reply {
                session: attempt.session.clone(),
                opened_by: attempt.opened_by.clone(),
                n: attempt.n,
                answer: ReplyAnswer::Submitted,
                started: None,
            },
            71,
        );
        let recorded = nudged(dir.path());
        assert_eq!(recorded.len(), 1, "{acts:?}");
        assert_eq!(
            recorded[0].outcome,
            crate::cli::nudge_log::Outcome::Reported
        );
        assert_eq!(recorded[0].text, wake_text(&tag));
        assert!(matches!(&recorded[0].trigger,
            crate::cli::nudge_log::Trigger::Retry { class, .. } if class == "overloaded"));
        assert!(dispatches(&acts).is_empty());
        assert!(!pending_path(dir.path()).exists());
    }

    /// An agent taken off the roster before the monitor restarted: its
    /// saved attempt is found when the monitor starts, by the agent's own
    /// directory, and settled at its deadline there.
    #[test]
    fn a_restart_finds_an_attempt_whose_agent_left_the_roster() {
        let (d, dir, _, attempt, tag) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        drop(d);
        let root = tempfile::tempdir().unwrap();
        let away = root.path().join(label().as_str());
        std::fs::create_dir_all(&away).unwrap();
        std::fs::copy(pending_path(dir.path()), pending_path(&away)).unwrap();
        let mut d = driver();
        d.discover_pending(root.path());
        assert_eq!(d.next_due(), Some(60 + ANSWER_WITHIN));
        let acts = d.due(60 + ANSWER_WITHIN, |_, _| Gate::Go);
        assert!(dispatches(&acts).is_empty(), "nothing is sent again");
        assert!(
            matches!(&nudged(&away)[..], [r] if r.text == wake_text(&tag)
                && r.attempt.ends_with(&format!(":{}", attempt.n))),
            "{:?}",
            nudged(&away)
        );
        assert!(!pending_path(&away).exists());
        assert_eq!(d.next_due(), None);
    }

    /// A helper's reply for an agent no longer on the roster is still read,
    /// from the directory its attempt is pending in, as that attempt's
    /// report.
    #[test]
    fn a_reply_for_an_agent_off_the_roster_is_its_attempts_report() {
        let (mut d, dir, _, attempt, _) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        d.reconcile(Vec::new(), 61);
        let acts = d.answered(
            &label(),
            Reply {
                session: attempt.session.clone(),
                opened_by: attempt.opened_by.clone(),
                n: attempt.n,
                answer: ReplyAnswer::Submitted,
                started: None,
            },
            62,
        );
        assert!(dispatches(&acts).is_empty());
        assert!(matches!(
            &nudged(dir.path())[..],
            [r] if r.outcome == crate::cli::nudge_log::Outcome::Reported
        ));
        assert!(!pending_path(dir.path()).exists());
    }

    /// The row is in the journal before the attempt stops being pending,
    /// so nothing else has to write it; and a stop between the two, which
    /// leaves both, settles again on the next start as one row.
    #[test]
    fn an_attempt_stops_being_pending_only_after_its_row_is_written() {
        let (mut d, dir, _, attempt, _) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        let saved = std::fs::read(pending_path(dir.path())).unwrap();
        d.answer(&label(), &attempt, Answer::Submitted { started: None }, 61);
        assert_eq!(nudged(dir.path()).len(), 1, "written by the answer itself");
        assert!(!pending_path(dir.path()).exists());

        let root = tempfile::tempdir().unwrap();
        let away = root.path().join(label().as_str());
        std::fs::create_dir_all(&away).unwrap();
        std::fs::copy(
            crate::cli::nudge_log::path(dir.path()),
            crate::cli::nudge_log::path(&away),
        )
        .unwrap();
        std::fs::write(pending_path(&away), saved.clone()).unwrap();
        let mut d = driver();
        d.discover_pending(root.path());
        d.due(60 + ANSWER_WITHIN, |_, _| Gate::Go);
        assert_eq!(nudged(&away).len(), 1, "one row for the attempt");

        let (mut d, dir, _, attempt, _) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            d.settle_with(
                &label(),
                &attempt,
                |_| crate::cli::nudge_log::Outcome::Submitted,
                61,
                |_, _| panic!("the process stops while writing the row"),
            )
        }));
        assert!(stopped.is_err());
        assert!(
            pending_path(dir.path()).exists(),
            "still pending, for the next start to settle"
        );
        assert!(!pending_path(&away).exists());
    }

    /// A monitor that restarts past an attempt's deadline settles it once,
    /// for an agent on the roster or off it: a reply that reaches it before
    /// its timer runs is the attempt's report, with the reply's own
    /// outcome; with none, or one that comes only after the timer, the
    /// attempt is settled as unanswered. Nothing is sent again, and nothing
    /// is left pending.
    #[test]
    fn an_overdue_restart_settles_the_attempt_once() {
        use crate::cli::nudge_log::Outcome;
        for on_roster in [true, false] {
            for timer_first in [true, false] {
                for reply in [
                    Some(ReplyAnswer::Submitted),
                    Some(ReplyAnswer::Refused),
                    Some(ReplyAnswer::Indeterminate),
                    None,
                ] {
                    let (d, dir, record, attempt, _) =
                        dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
                    drop(d);
                    let root = tempfile::tempdir().unwrap();
                    let agent = root.path().join(label().as_str());
                    std::fs::create_dir_all(&agent).unwrap();
                    std::fs::copy(pending_path(dir.path()), pending_path(&agent)).unwrap();
                    let answer = |d: &mut Driver| match reply {
                        Some(answer) => d.answered(
                            &label(),
                            Reply {
                                session: attempt.session.clone(),
                                opened_by: attempt.opened_by.clone(),
                                n: attempt.n,
                                answer,
                                started: None,
                            },
                            500,
                        ),
                        None => Vec::new(),
                    };
                    let mut d = driver();
                    d.discover_pending(root.path());
                    let facts = match on_roster {
                        true => vec![facts("claude", &agent, &record, "session-one", true, false)],
                        false => Vec::new(),
                    };
                    d.reconcile(facts, 500);
                    let mut acts = Vec::new();
                    if timer_first {
                        acts.extend(d.due(500, |_, _| Gate::Go));
                        acts.extend(answer(&mut d));
                    } else {
                        acts.extend(answer(&mut d));
                        acts.extend(d.due(500, |_, _| Gate::Go));
                    }
                    let case = format!("roster {on_roster} timer first {timer_first} {reply:?}");
                    let recorded = nudged(&agent);
                    assert_eq!(recorded.len(), 1, "{case}: {recorded:?}");
                    let want_unanswered = matches!(&recorded[0].outcome,
                        Outcome::Indeterminate { reason } if reason == "no answer came");
                    match reply.filter(|_| !timer_first) {
                        Some(ReplyAnswer::Submitted) => {
                            assert_eq!(recorded[0].outcome, Outcome::Reported, "{case}")
                        }
                        Some(ReplyAnswer::Refused) => assert!(
                            matches!(recorded[0].outcome, Outcome::Refused { .. }),
                            "{case}"
                        ),
                        Some(ReplyAnswer::Indeterminate) => assert!(
                            matches!(&recorded[0].outcome, Outcome::Indeterminate { reason }
                                if reason != "no answer came"),
                            "{case}"
                        ),
                        None => assert!(want_unanswered, "{case}"),
                    }
                    assert!(dispatches(&acts).is_empty(), "{case}: nothing sent again");
                    assert!(!pending_path(&agent).exists(), "{case}");
                }
            }
        }
    }

    /// An attempt nothing ever answered is history when its deadline
    /// passes, as uncertain; an answer after that adds nothing. An attempt
    /// that was answered gains no second row when its start is not seen.
    #[test]
    fn an_unanswered_attempt_is_uncertain_history_once() {
        let (mut d, dir, _rollout, attempt, _) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        let acts = d.due(60 + ANSWER_WITHIN, |_, _| Gate::Go);
        let recorded = nudged(dir.path());
        assert_eq!(recorded.len(), 1, "{acts:?}");
        assert!(matches!(
            &recorded[0].outcome,
            crate::cli::nudge_log::Outcome::Indeterminate { reason } if reason == "no answer came"
        ));
        d.answer(&label(), &attempt, Answer::Submitted { started: None }, 200);
        assert_eq!(nudged(dir.path()).len(), 1, "a late answer adds nothing");

        let (mut d, dir, _rollout, attempt, _) =
            dispatched_attempt(Tool::Claude, Transport::Helper, &claude_failed());
        d.answer(&label(), &attempt, Answer::Submitted { started: None }, 61);
        assert_eq!(nudged(dir.path()).len(), 1);
        d.due(61 + CONFIRM_WITHIN, |_, _| Gate::Go);
        assert_eq!(nudged(dir.path()).len(), 1, "no second row");
    }

    /// While storage is held, nothing tries to write: not a record event,
    /// not an answer. What they brought is kept for the decision at the
    /// hold's end.
    #[test]
    fn nothing_writes_during_a_storage_hold_and_nothing_is_lost() {
        enable(Tool::Codex, Some(Transport::Helper));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        let acts = d.due(60, |_, _| Gate::Go);
        let attempt = dispatches(&acts)[0].0.clone();
        let blocked = block_storage(dir.path());
        let acts = d.answer(&label(), &attempt, Answer::Submitted { started: None }, 61);
        assert!(acts.is_empty(), "{acts:?}");
        assert_eq!(
            nudged(dir.path()).len(),
            1,
            "the history is kept through the hold"
        );
        let held = d.next_due();
        assert_eq!(held, Some(61 + REPORT_WITHIN));
        assert!(touched(&mut d, &rollout, 62).is_empty());
        assert_eq!(d.next_due(), held, "an event during the hold wrote nothing");

        unblock_storage(blocked, dir.path());
        refold(&mut d, dir.path(), &rollout, 63);
        assert_eq!(
            load(dir.path()).unwrap().attempts[0].disposition,
            Disposition::Submitted,
            "the answer from the hold was applied"
        );
    }

    /// An escalation that could not be stored is not lost: its decision is
    /// made once the agent's state moves, and only its report has a
    /// deadline meanwhile.
    #[test]
    fn an_escalation_that_could_not_be_stored_is_made_after_the_hold() {
        // Escalation, which needs no transport, is how this reads the record.
        enable(Tool::Codex, None);
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let blocked = block_storage(dir.path());
        let mut d = driver();
        let acts = d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        assert_eq!(waiting_for_you(dir.path()), None, "{acts:?}");
        assert_eq!(d.next_due(), Some(REPORT_WITHIN));
        unblock_storage(blocked, dir.path());
        let acts = refold(&mut d, dir.path(), &rollout, 10);
        assert!(waiting_for_you(dir.path()).is_some(), "{acts:?}");
        assert_eq!(d.next_due(), None);
        assert!(
            d.due(REPORT_WITHIN * 2, |_, _| Gate::Go).is_empty(),
            "told once"
        );
    }

    /// An uncertain answer held across a storage failure, overtaken by the
    /// agent finishing a turn: what is stored and told is the finish, not
    /// the escalation the answer alone would have meant.
    #[test]
    fn a_held_answer_overtaken_by_recovery_tells_nobody() {
        enable(Tool::Codex, Some(Transport::Helper));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        let attempt = dispatches(&d.due(60, |_, _| Gate::Go))[0].0.clone();
        let blocked = block_storage(dir.path());
        assert!(
            d.answer(&label(), &attempt, Answer::Indeterminate, 61)
                .is_empty()
        );
        append(&rollout, &[&line(STARTED, "t2"), &line(DONE, "t2")]);
        assert!(touched(&mut d, &rollout, 62).is_empty());

        unblock_storage(blocked, dir.path());
        let acts = refold(&mut d, dir.path(), &rollout, 63);
        assert_eq!(waiting_for_you(dir.path()), None, "{acts:?}");
        let ep = load(dir.path()).unwrap();
        assert_eq!(
            (ep.kind, ep.opened_by.as_str(), ep.state),
            (Kind::Idle, "t2", State::Waiting),
            "the finished turn is a new, idle, interval"
        );
    }

    /// A held answer for one episode, then a person's turn that fails
    /// differently: the stored episode and its reason are the new
    /// failure's, and the old escalation is never stored.
    #[test]
    fn a_held_answer_overtaken_by_a_new_failure_tells_only_the_new_one() {
        enable(Tool::Codex, Some(Transport::Helper));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            0,
        );
        let attempt = dispatches(&d.due(60, |_, _| Gate::Go))[0].0.clone();
        let blocked = block_storage(dir.path());
        let started = Answer::Submitted {
            started: Some("a1".into()),
        };
        assert!(d.answer(&label(), &attempt, started, 61).is_empty());
        let billing = FAILED.replace("server_overloaded", "billing_error");
        append(&rollout, &[&line(STARTED, "p1"), &line(&billing, "p1")]);
        assert!(touched(&mut d, &rollout, 62).is_empty());

        unblock_storage(blocked, dir.path());
        let acts = refold(&mut d, dir.path(), &rollout, 63);
        assert!(
            waiting_for_you(dir.path()).is_some_and(|t| t.contains("billing_error")),
            "{acts:?}"
        );
        let ep = load(dir.path()).unwrap();
        assert_eq!((ep.opened_by.as_str(), ep.state), ("p1", State::Escalated));
    }

    /// `prompt` of session-one asks a question, the session bound as the
    /// question hook requires.
    fn ask(dir: &Path, prompt: &str) {
        crate::agent_store::state::tests::bind(dir, Tool::Claude, "session-one");
        crate::cli::question_state::observe(
            dir,
            [crate::cli::question_state::Observation::Asked {
                key: crate::cli::question_state::Key {
                    session: "session-one".into(),
                    prompt: prompt.into(),
                    tool_use: "t".into(),
                },
                header: "Which?".into(),
                input: "h".into(),
            }],
        );
        assert!(asking(dir), "asked");
    }

    fn asking(dir: &Path) -> bool {
        crate::cli::question_state::asking(dir, "session-one").is_some()
    }

    /// A question whose turn failed on a provider error (no result hook, no
    /// Stop, the binding unchanged) is over once the record is read, and so
    /// is one a newer prompt has left behind; one still waiting is not.
    #[test]
    fn the_record_ends_questions_its_turns_have_left() {
        let error = r#"{"type":"assistant","isApiErrorMessage":true,"error":"overloaded"}"#;
        for (lines, still) in [
            (vec![user("p1")], true),
            (vec![user("p1"), error.to_string()], false),
            (vec![user("p1"), user("p2")], false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let transcript = dir.path().join("t.jsonl");
            append(
                &transcript,
                &lines.iter().map(String::as_str).collect::<Vec<_>>(),
            );
            ask(dir.path(), "p1");
            let mut d = driver();
            d.reconcile(
                vec![facts(
                    "claude",
                    dir.path(),
                    &transcript,
                    "session-one",
                    true,
                    false,
                )],
                0,
            );
            assert_eq!(asking(dir.path()), still, "{lines:?}");
        }
    }

    /// A question still waiting outlives a restart: no hook is needed to
    /// keep it, and nothing in the record ends it.
    #[test]
    fn a_waiting_question_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        append(
            &transcript,
            &[r#"{"type":"user","promptId":"p1","message":{"content":"go"}}"#],
        );
        ask(dir.path(), "p1");
        for _ in 0..2 {
            let mut d = driver();
            d.reconcile(
                vec![facts(
                    "claude",
                    dir.path(),
                    &transcript,
                    "session-one",
                    true,
                    false,
                )],
                0,
            );
            assert!(asking(dir.path()));
        }
    }

    fn user(id: &str) -> String {
        format!(r#"{{"type":"user","promptId":"{id}","message":{{"content":"go"}}}}"#)
    }

    /// An idle Claude agent, owing nothing, with a question pending.
    fn claude_agent(dir: &Path, transcript: &Path) -> Driver {
        let mut d = driver();
        let acts = d.reconcile(
            vec![Facts {
                asking: true,
                ..facts("claude", dir, transcript, "session-one", false, false)
            }],
            0,
        );
        assert!(
            acts.iter().all(|a| matches!(a, Act::Watch(_))),
            "nothing is decided for it: {acts:?}"
        );
        d
    }

    /// A restart whose first read starts after the question's prompt, and
    /// after the Stop hook's stretch too, still finds the newer prompt
    /// that left it behind.
    #[test]
    fn a_restart_ends_a_question_older_than_what_it_reads() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        let filler = format!(r#"{{"type":"system","pad":"{}"}}"#, "x".repeat(1024));
        append(&transcript, &[&user("p1")]);
        append(&transcript, &vec![filler.as_str(); 300]);
        append(&transcript, &[&user("p2")]);
        ask(dir.path(), "p1");
        let (_, _, snap) = bootstrap(&transcript, Tool::Claude, "session-one").unwrap();
        assert_eq!(snap.ids().collect::<Vec<_>>(), vec!["p2"], "p1 is not read");
        claude_agent(dir.path(), &transcript);
        assert!(!asking(dir.path()));
    }

    /// A question's prompt published, then left behind by more turns than
    /// the snapshot keeps, all within one read, is still behind: the hook
    /// ran before the record held the prompt, so the read is the first to
    /// see it.
    #[test]
    fn a_long_read_ends_a_question_its_snapshot_never_held() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        append(&transcript, &[&user("p0")]);
        ask(dir.path(), "p1");
        let mut d = claude_agent(dir.path(), &transcript);
        assert!(asking(dir.path()));
        let mut later = vec![user("p1")];
        later.extend((0..SNAPSHOT_TURNS + 2).map(|i| user(&format!("q{i}"))));
        append(
            &transcript,
            &later.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        touched(&mut d, &transcript, 1);
        assert!(!asking(dir.path()));
    }

    /// A question cancelled in the terminal has no result hook and no
    /// Stop, only its result in the record: that ends it, read live or
    /// found on a restart.
    #[test]
    fn a_cancelled_question_ends_on_its_recorded_result() {
        let rejected = r#"{"type":"user","promptId":"p1","message":{"content":[{"type":"tool_result","tool_use_id":"t","is_error":true}]}}"#;
        for restart in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let transcript = dir.path().join("t.jsonl");
            append(&transcript, &[&user("p1")]);
            ask(dir.path(), "p1");
            if restart {
                append(&transcript, &[rejected]);
                claude_agent(dir.path(), &transcript);
            } else {
                let mut d = claude_agent(dir.path(), &transcript);
                assert!(asking(dir.path()));
                append(&transcript, &[rejected]);
                touched(&mut d, &transcript, 1);
            }
            assert!(!asking(dir.path()), "restart: {restart}");
        }
    }

    /// An agent read only for its question is never recovered from what
    /// its record shows: a failed turn it owes nothing for is not acted on.
    #[test]
    fn a_record_read_for_a_question_decides_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        append(&transcript, &[&user("p1")]);
        ask(dir.path(), "p1");
        let mut d = claude_agent(dir.path(), &transcript);
        append(
            &transcript,
            &[
                r#"{"type":"assistant","promptId":"p1","isApiErrorMessage":true,"error":"overloaded"}"#,
            ],
        );
        let acts = touched(&mut d, &transcript, 1);
        assert!(acts.is_empty(), "{acts:?}");
        assert!(d.due(10_000, |_, _| Gate::Go).is_empty());
        assert!(
            !asking(dir.path()),
            "the failed turn still ends its question"
        );
    }

    const DURATION: &str = r#"{"type":"system","subtype":"turn_duration","durationMs":5}"#;
    const INTERRUPTED: &str = r#"{"type":"user","promptId":"P","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#;

    /// Claude closes every turn with `turn_duration`, a failed one too, and
    /// a person's interrupt is a user record of the same turn: the first end
    /// read is the turn's.
    #[test]
    fn claude_turns_end_on_their_first_recorded_end() {
        let read = |lines: &[&str]| {
            let mut r = RecordReader::new(Tool::Claude, "s1");
            let mut s = Snapshot::default();
            for l in lines {
                if let Some(f) = r.read(l) {
                    s.apply(f);
                }
            }
            s.latest().map(|t| t.outcome.clone())
        };
        let go = user("P");
        let error = r#"{"type":"assistant","isApiErrorMessage":true,"error":"overloaded"}"#;
        assert_eq!(read(&[&go, DURATION]), Some(Outcome::Completed));
        assert_eq!(
            read(&[&go, error, DURATION]),
            Some(Outcome::Failed("overloaded".into()))
        );
        assert_eq!(
            read(&[&go, INTERRUPTED, DURATION]),
            Some(Outcome::Interrupted)
        );
        assert_eq!(read(&[&go]), Some(Outcome::Running));
    }

    /// A Claude agent in a `.clank/worktrees/` checkout whose binding
    /// records no transcript is read where Claude writes one: the
    /// directory name is the one Claude gave such a checkout.
    #[test]
    fn a_claude_in_a_clank_worktree_reads_the_record_claude_wrote() {
        use crate::cli::agent_state::{Activity, load as published};
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let record = home
            .path()
            .join(".claude/projects/-x-repo--clank-worktrees-w/session-one.jsonl");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        append(&record, &[&user("P"), DURATION]);
        let mut f = facts("claude", dir.path(), &record, "session-one", true, false);
        f.session.transcript = None;
        crate::agent_store::state::tests::bind_session(dir.path(), &f.session);
        let mut d = Driver::new(
            PathBuf::from("/x/repo/.clank/worktrees/w"),
            home.path().to_path_buf(),
        );
        d.reconcile(vec![f], 0);
        assert_eq!(published(dir.path()).unwrap().activity, Activity::Idle);
    }

    /// Claude 2.1.308's record of an idle compaction: a finished turn, the
    /// `compact_boundary`, the summary as a `user` record under that turn's
    /// promptId, and "Compacted while idle".
    const IDLE_COMPACTION: &str = include_str!("../../tests/fixtures/claude_idle_compaction.jsonl");
    const COMPACTED_TURN: &str = "39853d54-8cd0-40a0-ac97-a8fd8111f7a6";

    fn compact_summary(id: &str) -> String {
        format!(
            r#"{{"type":"user","promptId":"{id}","isCompactSummary":true,"message":{{"content":"summary"}}}}"#
        )
    }

    /// A summary starts no turn and ends none: a turn compacted mid-way is
    /// still running when its next record is read from the summary on, and
    /// a stopped or failed turn keeps its outcome.
    #[test]
    fn a_compaction_summary_starts_no_turn() {
        let read = |lines: &[&str]| {
            let mut r = RecordReader::new(Tool::Claude, "s1");
            let mut s = Snapshot::default();
            for l in lines {
                if let Some(f) = r.read(l) {
                    s.apply(f);
                }
            }
            (s.latest().map(|t| t.outcome.clone()), s.anchored())
        };
        let go = user("P");
        let summary = compact_summary("P");
        let result = r#"{"type":"user","promptId":"P","message":{"content":[{"type":"tool_result","content":"x"}]}}"#;
        let error = r#"{"type":"assistant","isApiErrorMessage":true,"error":"overloaded"}"#;
        assert_eq!(read(&[DURATION, &summary]), (None, false));
        assert_eq!(read(&[&summary, result]), (Some(Outcome::Running), true));
        assert_eq!(
            read(&[&go, INTERRUPTED, DURATION, &summary]),
            (Some(Outcome::Interrupted), true)
        );
        assert_eq!(
            read(&[&go, error, DURATION, &summary]),
            (Some(Outcome::Failed("overloaded".into())), true)
        );
    }

    /// The incident's record, with its compacted turn's prompt further back
    /// than the first read-back window, as it was: the agent reads idle, so
    /// with its park lost to the compaction recovery nudges it for the work
    /// it owes. A person's prompt after the summary is a turn.
    #[test]
    fn an_idle_compaction_leaves_its_agent_idle_and_nudged() {
        use crate::cli::agent_state::{Activity, load as published};
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        let (prompt, rest) = IDLE_COMPACTION.split_once('\n').unwrap();
        let filler = format!(
            r#"{{"type":"api-request-blob","pad":"{}"}}"#,
            "x".repeat(1024)
        );
        append(&transcript, &[prompt]);
        append(&transcript, &vec![filler.as_str(); 300]);
        append(&transcript, &rest.lines().collect::<Vec<_>>());

        let (_, _, snap) = bootstrap(&transcript, Tool::Claude, "session-one").unwrap();
        assert_eq!(
            snap.latest().map(|t| (t.id.as_str(), t.outcome.clone())),
            Some((COMPACTED_TURN, Outcome::Completed))
        );
        let mut d = driver();
        d.reconcile(
            vec![facts(
                "claude",
                dir.path(),
                &transcript,
                "session-one",
                true,
                false,
            )],
            0,
        );
        assert_eq!(published(dir.path()).unwrap().activity, Activity::Idle);
        let acts = d.due(IDLE_WAITS[0], |_, _| Gate::Go);
        assert!(
            matches!(acts.as_slice(), [Act::Dispatch { target, .. }] if target == COMPACTED_TURN),
            "{acts:?}"
        );

        append(
            &transcript,
            &[
                r#"{"type":"user","promptId":"8570df09-722c-4974-9d65-0e83d539048a","message":{"role":"user","content":"ping"},"version":"2.1.308"}"#,
            ],
        );
        let (_, _, snap) = bootstrap(&transcript, Tool::Claude, "session-one").unwrap();
        assert_eq!(
            snap.latest().map(|t| t.outcome.clone()),
            Some(Outcome::Running)
        );
    }

    /// `ctx` for an agent that owes work and has no wait to take it.
    fn owing(now: u64, transport: Option<Transport>, gate: Option<Gate>) -> Ctx<'static> {
        Ctx {
            obligated: true,
            ..ctx(now, transport, gate)
        }
    }

    fn done(id: &str) -> Fact {
        ended(id, Outcome::Completed)
    }

    /// An agent whose turn ended the ordinary way while it owes work is
    /// nudged after its settle period, and only then: not when it owes
    /// nothing, not after a stopped turn, and not while the harness retries.
    #[test]
    fn an_idle_agent_owing_work_is_nudged_after_it_settles() {
        let s = snap([started("t1"), done("t1")]);
        let (ep, fx) = decide(None, &s, &owing(0, HELPER, None));
        assert!(fx.is_empty());
        let ep = ep.unwrap();
        assert_eq!(
            (ep.kind, ep.state, ep.wait.at()),
            (Kind::Idle, State::Waiting, Some(IDLE_WAITS[0]))
        );
        let (_, fx) = decide(Some(ep.clone()), &s, &owing(IDLE_WAITS[0] - 1, HELPER, GO));
        assert!(fx.is_empty(), "not before it settles");
        let (ep, fx) = decide(Some(ep), &s, &owing(IDLE_WAITS[0], HELPER, GO));
        assert!(
            matches!(fx.as_slice(), [Effect::Dispatch { n: 1, target, .. }] if target == "t1"),
            "{fx:?}"
        );
        assert_eq!(ep.unwrap().state, State::Dispatched);

        assert_eq!(
            decide(None, &s, &ctx(0, HELPER, None)),
            (None, Vec::new()),
            "owes nothing"
        );
        let stopped = snap([started("t1"), ended("t1", Outcome::Interrupted)]);
        assert_eq!(
            decide(None, &stopped, &owing(0, HELPER, None)),
            (None, Vec::new())
        );
        let mut retrying = snap([started("t1"), done("t1")]);
        retrying.apply(Fact::NativeRetry);
        assert_eq!(
            decide(None, &retrying, &owing(0, HELPER, None)),
            (None, Vec::new())
        );
    }

    /// Each suppressor the gate reports holds an idle nudge back, and a
    /// person's turn ends the episode.
    #[test]
    fn suppressors_hold_an_idle_nudge_and_a_new_turn_ends_it() {
        let s = snap([started("t1"), done("t1")]);
        let ep = decide(None, &s, &owing(0, HELPER, None)).0;
        for gate in [Gate::Hold, Gate::Unobserved] {
            let (ep, fx) = decide(ep.clone(), &s, &owing(IDLE_WAITS[0], HELPER, Some(gate)));
            assert!(fx.is_empty(), "{gate:?}");
            assert_eq!(ep.unwrap().state, State::Waiting, "{gate:?}");
        }
        let (_, fx) = decide(
            ep.clone(),
            &s,
            &owing(IDLE_WAITS[0], HELPER, Some(Gate::AutoOff)),
        );
        assert!(fx.is_empty());
        let mut s = s;
        s.apply(started("p1"));
        let (ep, fx) = decide(ep, &s, &owing(IDLE_WAITS[0], HELPER, GO));
        assert!(fx.is_empty());
        assert_eq!(ep.unwrap().state, State::Closed, "a person took it back");
    }

    /// Without a resume capability an idle agent is never nudged: after its
    /// settle period it is left to a person, with the reason.
    #[test]
    fn without_a_capability_an_idle_agent_is_only_explained() {
        let s = snap([started("t1"), done("t1")]);
        let ep = decide(None, &s, &owing(0, None, None)).0;
        assert_eq!(told(&ep), None, "not before it settles");
        let (ep, fx) = decide(ep, &s, &owing(IDLE_WAITS[0], None, GO));
        assert!(fx.is_empty());
        assert!(
            told(&ep).is_some_and(|t| t.contains("idle") && t.contains("no way to resume")),
            "{ep:?}"
        );
    }

    /// Dispatch an idle episode's next attempt, have it start as `id`, and
    /// read it ending with `end`.
    fn nudge_round(
        ep: Episode,
        s: &mut Snapshot,
        now: u64,
        id: &str,
        end: Fact,
    ) -> Option<Episode> {
        let (ep, fx) = decide(Some(ep), s, &owing(now, HELPER, GO));
        let Some(Effect::Dispatch { n, .. }) = fx.first() else {
            panic!("no dispatch at {now}: {ep:?}");
        };
        let ep = submitted(ep.unwrap(), *n, Some(id), now);
        s.apply(started(id));
        s.apply(end);
        decide(Some(ep), s, &owing(now + 1, HELPER, None)).0
    }

    /// A nudged turn that ends with the work still owed is idle again, on
    /// the same budget: two nudges, then a person.
    #[test]
    fn an_idle_episode_has_two_nudges_then_a_person() {
        let mut s = snap([started("t1"), done("t1")]);
        let ep = decide(None, &s, &owing(0, HELPER, None)).0.unwrap();
        let ep = nudge_round(ep, &mut s, IDLE_WAITS[0], "a1", done("a1")).unwrap();
        assert_eq!(
            (ep.state, ep.failed_turn.as_str(), ep.wait.at()),
            (
                State::Waiting,
                "a1",
                Some(IDLE_WAITS[0] + 1 + IDLE_WAITS[1])
            )
        );
        let at = ep.wait.at().unwrap();
        let ep = nudge_round(ep, &mut s, at, "a2", done("a2"));
        assert!(
            told(&ep).is_some_and(|t| t.contains("did not get it going")),
            "{ep:?}"
        );
        assert_eq!(ep.unwrap().spent(), 2);
    }

    /// A nudged turn that fails on a provider error stays in its episode:
    /// what was spent stays spent, so the smaller budget left decides.
    #[test]
    fn a_nudged_turn_that_fails_spends_from_the_same_budget() {
        let mut s = snap([started("t1"), done("t1")]);
        let ep = decide(None, &s, &owing(0, HELPER, None)).0.unwrap();
        let ep = nudge_round(
            ep,
            &mut s,
            IDLE_WAITS[0],
            "a1",
            failed("a1", "server_error"),
        )
        .unwrap();
        assert_eq!(
            (ep.kind, ep.opened_by.as_str(), ep.class.as_str(), ep.state),
            (Kind::Idle, "t1", "server_error", State::Waiting)
        );
        assert_eq!(
            ep.wait.at(),
            Some(IDLE_WAITS[0] + 1 + retries("server_error")[1])
        );
        let at = ep.wait.at().unwrap();
        let ep = nudge_round(ep, &mut s, at, "a2", failed("a2", "server_error"));
        assert!(
            told(&ep).is_some(),
            "server_error has a third retry, but the idle budget is spent: {ep:?}"
        );

        let mut s = snap([started("t1"), done("t1")]);
        let ep = decide(None, &s, &owing(0, HELPER, None)).0.unwrap();
        let ep = nudge_round(
            ep,
            &mut s,
            IDLE_WAITS[0],
            "a1",
            failed("a1", "billing_error"),
        );
        assert!(
            told(&ep).is_some_and(|t| t.contains("needs a person")),
            "{ep:?}"
        );
    }

    /// A failure is its own episode, never an idle nudge, whatever its
    /// class; and with one live, the idle path opens nothing beside it.
    #[test]
    fn a_failure_never_becomes_an_idle_nudge() {
        let s = snap([started("t1"), failed("t1", "authentication_failed")]);
        let ep = decide(None, &s, &owing(0, HELPER, None)).0.unwrap();
        assert_eq!((ep.kind, ep.state), (Kind::Failed, State::Escalated));
        let (ep, fx) = decide(Some(ep), &s, &owing(10_000, HELPER, GO));
        assert!(fx.is_empty());
        assert_eq!(ep.unwrap().kind, Kind::Failed);
    }

    /// One attempt in flight per agent: while one is out, a deadline adds
    /// none, whatever else the record shows.
    #[test]
    fn one_attempt_is_in_flight_at_a_time() {
        let s = snap([started("t1"), done("t1")]);
        let ep = decide(None, &s, &owing(0, HELPER, None)).0;
        let (ep, fx) = decide(ep, &s, &owing(IDLE_WAITS[0], HELPER, GO));
        assert_eq!(fx.len(), 1);
        for now in [IDLE_WAITS[0] + 1, IDLE_WAITS[0] + ANSWER_WITHIN - 1] {
            let (_, fx) = decide(ep.clone(), &s, &owing(now, HELPER, GO));
            assert!(fx.is_empty(), "{now}");
        }
    }

    fn blind(identity: &str) -> Ctx<'static> {
        Ctx {
            readable: false,
            fallback: Some(Fallback {
                identity: identity.into(),
                every: 600,
            }),
            ..owing(0, HELPER, None)
        }
    }

    fn at(now: u64, gate: Option<Gate>, ctx: Ctx<'static>) -> Ctx<'static> {
        Ctx { now, gate, ..ctx }
    }

    /// An unreadable record is status-only unless `blind_nudge` is set.
    #[test]
    fn unknown_is_never_nudged_without_the_opt_in() {
        let none = Snapshot::default();
        let unreadable = Ctx {
            readable: false,
            ..owing(0, HELPER, None)
        };
        assert_eq!(decide(None, &none, &unreadable), (None, Vec::new()));
        let ep = decide(None, &none, &blind("w1")).0.unwrap();
        assert_eq!((ep.kind, ep.wait.at()), (Kind::Fallback, Some(600)));
    }

    /// A blind nudge whose checks find nowhere to send waits its interval,
    /// doubling, and stops after its cap; one that is sent latches, and is
    /// never sent again in that interval.
    #[test]
    fn a_blind_nudge_is_bounded_and_sends_at_most_once() {
        let none = Snapshot::default();
        let mut ep = decide(None, &none, &blind("w1")).0.unwrap();
        let mut waits = Vec::new();
        for _ in 0..FALLBACK_CHECKS {
            let now = ep.wait.at().unwrap();
            let (next, fx) = decide(
                Some(ep),
                &none,
                &at(now, Some(Gate::Unobserved), blind("w1")),
            );
            let [Effect::Dispatch { n, .. }] = fx.as_slice() else {
                panic!("{fx:?}");
            };
            ep = answered(
                next.unwrap(),
                *n,
                Answer::Unavailable,
                &at(now, None, blind("w1")),
            );
            waits.push(ep.wait.at().map(|t| t - now));
        }
        assert_eq!(
            waits,
            [Some(1200), Some(2400), Some(4800), Some(9600), None],
            "doubling, then a person"
        );
        assert!(told(&Some(ep.clone())).is_some());

        let ep = decide(None, &none, &blind("w1")).0.unwrap();
        let (ep, fx) = decide(Some(ep), &none, &at(600, GO, blind("w1")));
        assert_eq!(fx.len(), 1);
        let ep = answered(
            ep.unwrap(),
            1,
            Answer::Submitted { started: None },
            &at(601, None, blind("w1")),
        );
        assert_eq!(ep.state, State::Escalated, "latched");
        let (ep, fx) = decide(Some(ep), &none, &at(100_000, GO, blind("w1")));
        assert!(fx.is_empty(), "never sent again");
        assert_eq!(ep.as_ref().unwrap().attempts.len(), 1);

        let (ep, _) = decide(ep, &none, &blind("w2"));
        let ep = ep.unwrap();
        assert_eq!(
            (ep.opened_by.as_str(), ep.state, ep.attempts.len()),
            ("w2", State::Waiting, 0),
            "other work is another interval"
        );
        let readable = Ctx {
            readable: true,
            ..blind("w2")
        };
        let ep = decide(Some(ep), &none, &readable).0.unwrap();
        assert_eq!(
            (ep.kind, ep.opened_by.as_str()),
            (Kind::Idle, AT_PROMPT),
            "a readable record ends it: the agent is recovered at its prompt"
        );
    }

    /// The same work names the same interval in any order; other work, or
    /// none, names another.
    #[test]
    fn a_fallback_interval_is_named_by_its_work() {
        let a = fallback_identity(&["x".into(), "y".into()]);
        assert_eq!(a, fallback_identity(&["y".into(), "x".into()]));
        assert_ne!(a, fallback_identity(&["x".into()]));
        assert_ne!(a, fallback_identity(&["xy".into()]));
    }

    /// Claim an idle Codex agent's first nudge, with a typed transport.
    fn claimed_codex() -> (tempfile::TempDir, PathBuf, Driver, AttemptRef) {
        enable(Tool::Codex, Some(Transport::Typed));
        let (dir, record, mut d) = idle_codex();
        let acts = d.due(IDLE_WAITS[0], |_, _| Gate::Go);
        let attempt = dispatches(&acts)[0].0.clone();
        (dir, record, d, attempt)
    }

    fn live(role: &str) -> Live {
        Live {
            role: role.into(),
            work: vec!["continue plan=p".into()],
            bound: Some(first_launch()),
            transport: Transport::Typed,
            typing_into: Some(Tool::Codex),
        }
    }

    /// Whether a claimed attempt may still be sent is decided again from
    /// what the driver knows then: each change since the claim vetoes it.
    #[test]
    fn a_claimed_send_is_vetoed_by_any_change_since_the_claim() {
        let (_dir, _record, mut d, attempt) = claimed_codex();
        assert!(d.may_send(&label(), &attempt, &live("master")).is_ok());
        for change in [
            "newer turn",
            "auto off",
            "attending",
            "asking",
            "work cleared",
            "own block",
            "session",
            "role",
        ] {
            let (dir, record, mut d, attempt) = claimed_codex();
            let mut f = codex_facts(dir.path(), &record, "session-one", true, false);
            match change {
                "newer turn" => append(&record, &[&line(STARTED, "t2")]),
                "auto off" => f.auto = false,
                "attending" => f.attended = true,
                "asking" => f.asking = true,
                "work cleared" => f.ledger = Default::default(),
                "own block" => f.blocked_on = Some("q".into()),
                "session" => f = codex_facts(dir.path(), &record, "session-two", true, false),
                _ => f.role = "commit".into(),
            }
            d.reconcile(vec![f], IDLE_WAITS[0] + 1);
            assert!(
                d.may_send(&label(), &attempt, &live("master")).is_err(),
                "{change}"
            );
        }
        let (_dir, _record, mut d, attempt) = claimed_codex();
        let other = AttemptRef {
            n: attempt.n + 1,
            ..attempt.clone()
        };
        assert!(
            d.may_send(&label(), &other, &live("master")).is_err(),
            "only the claimed attempt"
        );
        let (_dir, _record, mut d, attempt) = claimed_codex();
        assert!(
            d.may_send(&label(), &attempt, &live("commit")).is_err(),
            "a role changed on disk"
        );
        let done = Live {
            work: Vec::new(),
            ..live("master")
        };
        assert!(
            d.may_send(&label(), &attempt, &done).is_err(),
            "work done on disk"
        );
    }

    /// `split-backup-formal`: a Claude master stopped with work owed and
    /// nothing waiting for it. With its capability, it is nudged once after
    /// the settle period, by a typed submit naming the attempt, and the
    /// nudge is in its history as an idle one.
    #[test]
    fn a_stopped_master_owing_work_is_nudged_once() {
        use crate::cli::nudge_log::{Outcome as Said, Trigger};
        enable(Tool::Claude, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        append(&transcript, &[&user("p1"), DURATION]);
        let mut d = driver();
        let f = || {
            vec![facts(
                "claude",
                dir.path(),
                &transcript,
                "session-one",
                true,
                false,
            )]
        };
        let acts = d.reconcile(f(), 0);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        assert_eq!(d.next_due(), Some(IDLE_WAITS[0]));
        let acts = d.due(IDLE_WAITS[0], |_, _| Gate::Go);
        let [
            Act::Dispatch {
                attempt,
                transport,
                text,
                tag,
                ..
            },
        ] = acts.as_slice()
        else {
            panic!("{acts:?}");
        };
        assert_eq!(*transport, Transport::Typed);
        assert_eq!(text, &nudge_text(tag));
        let attempt = attempt.clone();
        d.answer(
            &label(),
            &attempt,
            Answer::Submitted { started: None },
            IDLE_WAITS[0] + 1,
        );
        assert!(matches!(
            &nudged(dir.path())[..],
            [r] if r.outcome == Said::Submitted && r.trigger == Trigger::Idle { attempt: 1, of: 2 }
        ));
        append(&transcript, &[&prompt("p2", &nudge_text(tag))]);
        touched(&mut d, &transcript, IDLE_WAITS[0] + 2);
        assert!(
            d.due(IDLE_WAITS[0] + 10_000, |_, _| Gate::Go)
                .iter()
                .all(|a| !matches!(a, Act::Dispatch { .. })),
            "nudged once: its turn is running"
        );
        assert_eq!(load(dir.path()).unwrap().state, State::Running);
    }

    /// The published state: an agent owing nothing is unobserved, never
    /// idle, and has no deadline, no watch and no pane read; one owing work
    /// is read and shown idle, with what holds a nudge back.
    #[test]
    fn the_published_state_never_calls_an_unobserved_agent_idle() {
        use crate::cli::agent_state::{Activity, Case, HandsOff, Nudge, load as published};
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(DONE, "t1")]);
        let mut d = driver();
        let acts = d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                false,
                true,
            )],
            0,
        );
        assert!(acts.is_empty(), "no watch: {acts:?}");
        assert_eq!(d.next_due(), None);
        let s = published(dir.path()).unwrap();
        assert_eq!(s.activity, Activity::Unobserved);
        assert_eq!(s.owed, None, "nothing owed puts it in no case");

        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )],
            5,
        );
        let s = published(dir.path()).unwrap();
        assert_eq!(
            (s.activity, s.since),
            (Activity::Idle, 5),
            "read before deciding"
        );
        assert_eq!(s.nudge, Nudge::At(5 + IDLE_WAITS[0]));
        assert_eq!(s.cannot_resume, None, "Codex is typed into");

        let mut off = codex_facts(dir.path(), &rollout, "session-one", true, false);
        off.auto = false;
        d.reconcile(vec![off], 6);
        let s = published(dir.path()).unwrap();
        assert_eq!(
            (s.activity, s.since),
            (Activity::Idle, 5),
            "since is semantic"
        );
        assert_eq!(
            s.owed.map(|o| o.case),
            Some(Case::HandsOff(HandsOff::AutoOff))
        );
    }

    /// The opt-in reaches the driver: an agent owing work whose record
    /// cannot be found is unknown, with no deadline, unless `blind_nudge`
    /// is set, and then its interval is the configured one.
    #[test]
    fn only_the_configured_fallback_schedules_an_unreadable_agent() {
        use crate::cli::agent_state::{Activity, load as published};
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("never-written.jsonl");
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(
                dir.path(),
                &missing,
                "session-one",
                true,
                false,
            )],
            0,
        );
        assert_eq!(d.next_due(), None);
        assert_eq!(load(dir.path()), None);
        assert!(matches!(
            published(dir.path()).unwrap().activity,
            Activity::Unknown(_)
        ));

        let mut f = codex_facts(dir.path(), &missing, "session-one", true, false);
        f.blind_nudge = Some(600);
        d.reconcile(vec![f], 10);
        assert_eq!(d.next_due(), Some(610));
        assert_eq!(load(dir.path()).unwrap().kind, Kind::Fallback);
    }

    /// A bound, auto agent that owes work, has no parked wait and is
    /// OBSERVED idle gets the monitor's look scheduled. Not being read
    /// is not idle, and neither is a record that cannot be read; and a
    /// question, block or qualifying attendance holds the look back.
    #[test]
    fn only_an_observed_idle_waiterless_agent_is_scheduled_a_look() {
        use crate::cli::agent_state::{Activity, Nudge, load as published};
        let looks = |f: fn(&Path, &Path) -> Facts, record: bool| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("record.jsonl");
            if record {
                append(&path, &[&line(STARTED, "t1"), &line(DONE, "t1")]);
            }
            let mut d = driver();
            d.reconcile(vec![f(dir.path(), &path)], 10);
            let s = published(dir.path()).unwrap();
            (s.activity, s.nudge, d.next_due())
        };
        let idle = |dir: &Path, record: &Path| codex_facts(dir, record, "session-one", true, false);

        assert_eq!(
            looks(idle, true),
            (
                Activity::Idle,
                Nudge::At(10 + IDLE_WAITS[0]),
                Some(10 + IDLE_WAITS[0])
            ),
        );

        let (activity, nudge, due) = looks(
            |dir, record| codex_facts(dir, record, "session-one", false, false),
            true,
        );
        assert_eq!(activity, Activity::Unobserved);
        assert!(!matches!(nudge, Nudge::At(_)) && due.is_none(), "{nudge:?}");

        let (activity, nudge, due) = looks(idle, false);
        assert!(matches!(activity, Activity::Unknown(_)), "{activity:?}");
        assert!(!matches!(nudge, Nudge::At(_)) && due.is_none(), "{nudge:?}");

        for (held, f) in [
            (
                "attending",
                (|dir: &Path, record: &Path| Facts {
                    attended: true,
                    blocked_on: None,
                    ..codex_facts(dir, record, "session-one", true, false)
                }) as fn(&Path, &Path) -> Facts,
            ),
            ("asking", |dir, record| Facts {
                asking: true,
                ..codex_facts(dir, record, "session-one", true, false)
            }),
        ] {
            let (activity, nudge, due) = looks(f, true);
            assert!(
                !matches!(nudge, Nudge::At(_)) && due.is_none(),
                "{held}: {activity:?} {nudge:?} {due:?}"
            );
        }
    }

    fn idle_codex() -> (tempfile::TempDir, PathBuf, Driver) {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.jsonl");
        append(&record, &[&line(STARTED, "t1"), &line(DONE, "t1")]);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(dir.path(), &record, "session-one", true, false)],
            0,
        );
        assert_eq!(d.next_due(), Some(IDLE_WAITS[0]));
        (dir, record, d)
    }

    /// Manual mode, and a question, block or attendance, each take the
    /// nudge's deadline away at the fold that sees them, not at the deadline.
    #[test]
    fn a_suppressor_takes_the_deadline_away_at_once() {
        for how in ["auto off", "attending", "asking"] {
            let (dir, record, mut d) = idle_codex();
            let mut f = codex_facts(dir.path(), &record, "session-one", true, false);
            match how {
                "auto off" => f.auto = false,
                "attending" => f.attended = true,
                _ => f.asking = true,
            }
            d.reconcile(vec![f], 1);
            assert_eq!(d.next_due(), None, "{how}");
            assert_eq!(load(dir.path()).unwrap().state, State::Waiting, "{how}");
        }
    }

    /// A role change is other work: the old role's nudge is forgotten.
    #[test]
    fn a_role_change_forgets_the_old_roles_nudge() {
        let (dir, record, mut d) = idle_codex();
        let mut f = codex_facts(dir.path(), &record, "session-one", true, false);
        f.role = "commit".into();
        d.reconcile(vec![f], 1);
        let ep = load(dir.path()).unwrap();
        assert_eq!(
            (ep.opened_by.as_str(), ep.wait.at()),
            ("t1", Some(1 + IDLE_WAITS[0])),
            "a fresh interval for the new role"
        );
    }

    /// A record that cannot be read any more is no longer evidence: the
    /// state says unknown rather than what it last said.
    #[test]
    fn a_failed_read_invalidates_what_was_read() {
        use crate::cli::agent_state::{Activity, load as published};
        let (dir, record, mut d) = idle_codex();
        assert_eq!(published(dir.path()).unwrap().activity, Activity::Idle);
        std::fs::remove_file(&record).unwrap();
        touched(&mut d, &record, 1);
        assert!(
            matches!(
                published(dir.path()).unwrap().activity,
                Activity::Unknown(_)
            ),
            "{:?}",
            published(dir.path())
        );
    }

    /// A record renamed over the old one is another record, even at the
    /// same length: it is read afresh.
    #[test]
    fn an_equal_length_replacement_is_read_afresh() {
        use crate::cli::agent_state::{Activity, load as published};
        let (dir, record, mut d) = idle_codex();
        let len = std::fs::metadata(&record).unwrap().len() as usize;
        let mut bytes = format!("{}\n", line(STARTED, "t2")).into_bytes();
        bytes.resize(len, b' ');
        let other = dir.path().join("replacement.jsonl");
        std::fs::write(&other, bytes).unwrap();
        std::fs::rename(&other, &record).unwrap();
        touched(&mut d, &record, 1);
        assert!(matches!(
            published(dir.path()).unwrap().activity,
            Activity::Working(_)
        ));
    }

    /// A new binding's state is its own: its age starts when it was bound.
    #[test]
    fn a_new_binding_starts_its_own_age() {
        use crate::cli::agent_state::load as published;
        let (dir, record, mut d) = idle_codex();
        d.reconcile(
            vec![codex_facts(dir.path(), &record, "session-two", true, false)],
            100,
        );
        assert_eq!(published(dir.path()).unwrap().since, 100);
    }

    /// Reset the claimed agent's interval with a role change, and claim
    /// the new interval's first attempt.
    fn reclaimed(d: &mut Driver, dir: &Path, record: &Path, now: u64) -> AttemptRef {
        let mut f = codex_facts(dir, record, "session-one", true, false);
        f.role = "commit".into();
        f.work = vec!["review other work".into()];
        d.reconcile(vec![f], now);
        let acts = d.due(now + IDLE_WAITS[0], |_, _| Gate::Go);
        dispatches(&acts)[0].0.clone()
    }

    /// An attempt's identity is never reused, though a role change resets
    /// the budget on the same turn: each interval's attempts are their own
    /// history rows.
    #[test]
    fn a_reset_interval_never_reuses_an_attempts_identity() {
        let (dir, record, mut d, first) = claimed_codex();
        d.answer(&label(), &first, Answer::Submitted { started: None }, 181);
        let second = reclaimed(&mut d, dir.path(), &record, 200);
        assert_ne!(first, second);
        d.answer(&label(), &second, Answer::Submitted { started: None }, 400);
        assert_eq!(nudged(dir.path()).len(), 2);
    }

    /// An old interval's answer, or its turn, is not the new interval's:
    /// it settles only its own history, and leaves the new claim claimed.
    #[test]
    fn an_old_intervals_answer_or_turn_is_not_the_new_ones() {
        let (dir, record, mut d, old) = claimed_codex();
        let new = reclaimed(&mut d, dir.path(), &record, 181);
        d.answer(&label(), &old, Answer::Submitted { started: None }, 400);
        let ep = load(dir.path()).unwrap();
        assert_eq!(
            ep.attempts.last().unwrap().disposition,
            Disposition::Claimed
        );
        assert_eq!(nudged(dir.path()).len(), 1, "the old attempt's own row");

        let old_attempt = Attempt {
            n: old.n,
            claimed_at: 0,
            transport: "typed".into(),
            target: "t1".into(),
            tag: format!("clank-recovery-t1-{}", old.n),
            started: None,
            disposition: Disposition::Submitted,
            unsent: None,
        };
        let new_turn = TurnRec {
            id: "x".into(),
            text: Some(nudge_text(&format!("clank-recovery-t1-{}", new.n))),
            outcome: Outcome::Running,
            retrying: false,
        };
        assert!(!old_attempt.made(&new_turn));
        let twelfth = TurnRec {
            text: Some(nudge_text("clank-recovery-t1-12")),
            ..new_turn
        };
        assert!(
            !Attempt {
                n: 1,
                tag: "clank-recovery-t1-1".into(),
                ..old_attempt
            }
            .made(&twelfth)
        );
    }

    /// The identity holds across a restart: after the episode is forgotten
    /// (its work cleared), a new driver continues past what was issued, by
    /// the history and by a claim still pending.
    #[test]
    fn a_restart_never_reuses_an_attempts_identity() {
        let (dir, record, mut d, first) = claimed_codex();
        d.answer(&label(), &first, Answer::Submitted { started: None }, 181);
        let cleared = |d: &mut Driver, now| {
            d.reconcile(
                vec![codex_facts(
                    dir.path(),
                    &record,
                    "session-one",
                    false,
                    false,
                )],
                now,
            );
            assert_eq!(load(dir.path()), None, "forgotten");
        };
        let claim = |d: &mut Driver, now| {
            d.reconcile(
                vec![codex_facts(dir.path(), &record, "session-one", true, false)],
                now,
            );
            let acts = d.due(now + IDLE_WAITS[0], |_, _| Gate::Go);
            dispatches(&acts)[0].0.clone()
        };
        cleared(&mut d, 190);
        drop(d);
        let mut d = driver();
        let second = claim(&mut d, 200);
        assert!(second.n > first.n, "{first:?} {second:?}");
        cleared(&mut d, 400);
        drop(d);
        let mut d = driver();
        let third = claim(&mut d, 500);
        assert!(
            third.n > second.n,
            "a pending claim counts too: {second:?} {third:?}"
        );
    }

    /// An attempt's identity is control state: a history that cannot be
    /// written changes nothing about the numbers issued after a reset.
    #[test]
    fn an_unwritable_history_never_recycles_an_identity() {
        let (dir, record, mut d, first) = claimed_codex();
        std::fs::create_dir(crate::cli::nudge_log::path(dir.path())).unwrap();
        d.answer(&label(), &first, Answer::Submitted { started: None }, 181);
        let second = reclaimed(&mut d, dir.path(), &record, 200);
        assert!(second.n > first.n, "{first:?} {second:?}");
    }

    /// A reset interval's first attempt is the first of its own budget in
    /// the history, whatever number it was issued.
    #[test]
    fn history_counts_each_interval_from_its_own_budget() {
        use crate::cli::nudge_log::Trigger;
        let (dir, record, mut d, first) = claimed_codex();
        d.answer(&label(), &first, Answer::Submitted { started: None }, 181);
        let second = reclaimed(&mut d, dir.path(), &record, 200);
        d.answer(&label(), &second, Answer::Submitted { started: None }, 400);
        let rows = nudged(dir.path());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].trigger, Trigger::Idle { attempt: 1, of: 2 });
        assert_ne!(rows[0].attempt, rows[1].attempt);
    }

    /// An issued number that cannot be read is not zero: nothing is
    /// claimed until it can be.
    #[test]
    fn an_unreadable_issued_number_claims_nothing() {
        enable(Tool::Codex, Some(Transport::Typed));
        let (dir, _record, mut d) = idle_codex();
        write_issued(dir.path(), "not a number");
        let acts = d.due(IDLE_WAITS[0], |_, _| Gate::Go);
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        assert!(d.due(IDLE_WAITS[0] + 1, |_, _| Gate::Go).is_empty());
        write_issued(dir.path(), 7);
        refold(&mut d, dir.path(), &_record, IDLE_WAITS[0] + 2);
        let acts = d.due(IDLE_WAITS[0] + 2, |_, _| Gate::Go);
        assert_eq!(dispatches(&acts)[0].0.n, 8);
    }

    /// A fault reading the issued number holds new claims, never what is
    /// already known: an answer that arrives during it is kept, and applied
    /// once the number can be read.
    #[test]
    fn an_issued_number_fault_keeps_answers() {
        for answer in [Answer::Submitted { started: None }, Answer::Indeterminate] {
            let (dir, record, mut d, attempt) = claimed_codex();
            write_issued(dir.path(), "corrupt");
            d.answer(&label(), &attempt, answer.clone(), 181);
            write_issued(dir.path(), attempt.n);
            refold(&mut d, dir.path(), &record, 182);
            let want = match answer {
                Answer::Submitted { .. } => Disposition::Submitted,
                _ => Disposition::Indeterminate,
            };
            assert_eq!(
                load(dir.path())
                    .unwrap()
                    .attempts
                    .last()
                    .unwrap()
                    .disposition,
                want,
                "{answer:?}"
            );
        }
    }

    /// A failure's report has one deadline, set by its first failure:
    /// folds, record events and the failures they retry, once the broken
    /// number's file has moved, neither move it nor schedule anything else.
    #[test]
    fn folds_inside_a_hold_do_not_move_it() {
        let (dir, record, mut d, _) = claimed_codex();
        write_issued(dir.path(), "corrupt");
        d.reconcile(
            vec![codex_facts(dir.path(), &record, "session-one", true, false)],
            181,
        );
        let report_by = |d: &Driver| {
            let w = d.agents.get(&label()).unwrap();
            w.failing.as_ref().map(|f| f.report_by)
        };
        assert_eq!(report_by(&d), Some(181 + REPORT_WITHIN));
        refold(&mut d, dir.path(), &record, 182);
        touched(&mut d, &record, 183);
        write_issued(dir.path(), "still corrupt");
        refold(&mut d, dir.path(), &record, 184);
        assert_eq!(report_by(&d), Some(181 + REPORT_WITHIN));
        assert_eq!(
            next_look(d.agents.get(&label()).unwrap()),
            Some(181 + REPORT_WITHIN)
        );
    }

    /// What changed during a hold is what its end decides from: work
    /// cleared during it forgets the episode; a suppressor holds it with no
    /// deadline.
    #[test]
    fn a_holds_end_decides_from_what_changed_during_it() {
        for change in ["work cleared", "auto off"] {
            enable(Tool::Codex, Some(Transport::Typed));
            let (dir, record, mut d) = idle_codex();
            write_issued(dir.path(), "corrupt");
            let mut f = codex_facts(dir.path(), &record, "session-one", true, false);
            d.reconcile(vec![f.clone()], 1);
            match change {
                "work cleared" => f.ledger = Default::default(),
                _ => f.auto = false,
            }
            d.reconcile(vec![f.clone()], 2);
            write_issued(dir.path(), 0);
            let mut acts = d.reconcile(vec![f], 3);
            acts.extend(d.due(IDLE_WAITS[0], |_, _| Gate::Go));
            assert!(dispatches(&acts).is_empty(), "{change}: {acts:?}");
            match change {
                "work cleared" => assert_eq!(load(dir.path()), None, "{change}"),
                _ => assert_eq!(d.next_due(), None, "{change}"),
            }
        }
    }

    /// A blind nudge's history counts its checks, those that found nowhere
    /// to send included: its cap is on checks.
    #[test]
    fn fallback_history_counts_its_checks() {
        use crate::cli::nudge_log::Trigger;
        enable(Tool::Codex, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.jsonl");
        let mut f = codex_facts(dir.path(), &missing, "session-one", true, false);
        f.blind_nudge = Some(600);
        let mut d = driver();
        d.reconcile(vec![f], 0);
        for now in [600, 1801] {
            let acts = d.due(now, |_, _| Gate::Go);
            let attempt = dispatches(&acts)[0].0.clone();
            d.answer(&label(), &attempt, Answer::Unavailable, now + 1);
        }
        let rows = nudged(dir.path());
        assert_eq!(
            rows.iter().map(|r| r.trigger.clone()).collect::<Vec<_>>(),
            [
                Trigger::Fallback { attempt: 1 },
                Trigger::Fallback { attempt: 2 }
            ]
        );
    }

    /// The facts of the claimed agent after its role became `commit`, with
    /// that role's own work.
    fn as_reviewer(dir: &Path, record: &Path) -> Facts {
        Facts {
            role: "commit".into(),
            work: vec!["the new role's review".into()],
            ..codex_facts(dir, record, "session-one", true, false)
        }
    }

    fn reviewer_live() -> Live {
        Live {
            role: "commit".into(),
            work: vec!["the new role's review".into()],
            bound: Some(first_launch()),
            transport: Transport::Typed,
            typing_into: Some(Tool::Codex),
        }
    }

    /// A role change seen during a hold, whether the issued number or the
    /// episode cannot be stored, fences the old role's claim at once, and
    /// is applied when the hold ends: the old interval retired, the new
    /// role's armed afresh, and numbers still never reused.
    #[test]
    fn a_role_change_during_a_hold_fences_the_claim_and_is_applied_after() {
        for hold in ["issued number", "episode storage"] {
            let (dir, record, mut d, old) = claimed_codex();
            let repair = match hold {
                "issued number" => {
                    write_issued(dir.path(), "corrupt");
                    None
                }
                _ => Some(block_storage(dir.path())),
            };
            d.reconcile(vec![as_reviewer(dir.path(), &record)], 182);
            assert!(
                d.agents.get(&label()).unwrap().failing.is_some(),
                "{hold}: held"
            );
            assert!(
                d.may_send(&label(), &old, &reviewer_live()).is_err(),
                "{hold}"
            );
            match repair {
                None => write_issued(dir.path(), old.n),
                Some(blocked) => unblock_storage(blocked, dir.path()),
            }
            d.reconcile(vec![as_reviewer(dir.path(), &record)], 183);
            let ep = load(dir.path()).unwrap();
            assert_eq!(
                (ep.role.as_str(), ep.state, ep.attempts.len()),
                ("commit", State::Waiting, 0),
                "{hold}: the new role's interval"
            );
            let acts = d.due(ep.wait.at().unwrap(), |_, _| Gate::Go);
            let new = dispatches(&acts)[0].0.clone();
            assert!(new.n > old.n, "{hold}: {old:?} {new:?}");
        }
    }

    /// A restarted driver never adopts another role's claim: the episode
    /// carries the role it was opened under.
    #[test]
    fn a_restart_never_adopts_another_roles_claim() {
        let (dir, record, d, old) = claimed_codex();
        drop(d);
        let mut d = driver();
        d.reconcile(vec![as_reviewer(dir.path(), &record)], 181);
        assert!(d.may_send(&label(), &old, &reviewer_live()).is_err());
        assert_eq!(load(dir.path()).unwrap().role, "commit");
    }

    /// The production selector: the harness's resume candidate, for a
    /// nudge and a retry alike.
    #[test]
    fn the_production_selector_follows_the_candidate() {
        assert_eq!(transport_for(Tool::Claude), Ok(Transport::Typed));
        assert_eq!(transport_for(Tool::Codex), Ok(Transport::Typed));
        assert_eq!(transport_for(Tool::Agy), Ok(Transport::Typed));
        assert_eq!(transport_for(Tool::OpenCode), Ok(Transport::Helper));
        assert_eq!(
            transport_for(Tool::Grok),
            Err(crate::cli::resume::NO_CANDIDATE)
        );
    }

    fn claude_line(line: &str) -> String {
        let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
        v["version"] = "2.1.280".into();
        v.to_string()
    }

    /// With nothing enabled by hand, a Claude agent that stopped owing work
    /// is nudged by a typed submit of the hint.
    #[test]
    fn an_idle_claude_is_nudged_by_typing() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        append(
            &transcript,
            &[&claude_line(&user("p1")), &claude_line(DURATION)],
        );
        let mut d = driver();
        let f = facts(
            "claude",
            dir.path(),
            &transcript,
            "session-one",
            true,
            false,
        );
        d.reconcile(vec![f], 0);
        let state = crate::cli::agent_state::load(dir.path()).unwrap();
        assert_eq!(state.cannot_resume, None);
        let acts = d.due(IDLE_WAITS[0], |_, _| Gate::Go);
        let [
            Act::Dispatch {
                transport,
                text,
                tag,
                ..
            },
        ] = acts.as_slice()
        else {
            panic!("{acts:?}");
        };
        assert_eq!(
            (*transport, text.clone()),
            (Transport::Typed, nudge_text(tag))
        );
    }

    fn rollout(dir: &Path, version: &str, last: &str) -> PathBuf {
        let record = dir.join("rollout.jsonl");
        let meta = serde_json::json!({
            "type": "session_meta",
            "payload": {"id": "session-one", "cli_version": version},
        });
        append(
            &record,
            &[&meta.to_string(), &line(STARTED, "t1"), &line(last, "t1")],
        );
        record
    }

    /// A Codex turn that failed at capacity is retried with no hand
    /// enabling, by typed submit.
    #[test]
    fn a_codex_capacity_failure_is_retried_by_typing() {
        let dir = tempfile::tempdir().unwrap();
        let record = rollout(dir.path(), "0.161.0", FAILED);
        let mut d = driver();
        d.reconcile(
            vec![codex_facts(dir.path(), &record, "session-one", true, false)],
            0,
        );
        let acts = d.due(retries("server_overloaded")[0], |_, _| Gate::Go);
        let [
            Act::Dispatch {
                transport,
                text,
                tag,
                ..
            },
        ] = acts.as_slice()
        else {
            panic!("{acts:?}");
        };
        assert_eq!(
            (*transport, text.clone()),
            (Transport::Typed, wake_text(tag))
        );
    }

    /// Answer each of the claimed Codex agent's typed nudges, from
    /// `first` on, with the next of `unsent`, each retry claimed when its
    /// wait has passed: the time of the last answer.
    fn unsent_each(d: &mut Driver, first: AttemptRef, unsent: &[Unsent]) -> u64 {
        let mut attempt = first;
        let mut now = IDLE_WAITS[0] + 1;
        for (i, why) in unsent.iter().enumerate() {
            d.answer(&label(), &attempt, Answer::Unsent(*why), now);
            if i + 1 < unsent.len() {
                now += UNAVAILABLE_WAIT;
                let acts = d.due(now, |_, _| Gate::Go);
                attempt = dispatches(&acts)[0].0.clone();
                now += 1;
            }
        }
        now
    }

    /// The incident: three typed nudges held back by text in the input
    /// box escalate to a person, and the status line, the episode on
    /// disk and the nudge history all say the input box was not empty,
    /// never that the transport did not answer.
    #[test]
    fn three_nudges_held_back_by_a_draft_say_so_not_never_answered() {
        let (dir, _record, mut d, attempt) = claimed_codex();
        let now = unsent_each(&mut d, attempt, &[Unsent::InputNotEmpty; 3]);
        let ep = load(dir.path()).unwrap();
        assert_eq!(ep.state, State::Escalated);
        assert_eq!(
            ep.attempts.iter().map(|a| a.unsent).collect::<Vec<_>>(),
            [Some(Unsent::InputNotEmpty); 3]
        );
        let state = crate::cli::agent_state::load(dir.path()).unwrap();
        let line = crate::cli::agent_state::line(&state, now);
        assert!(
            line.contains("nothing was sent in 3 tries because its input box was not empty"),
            "{line}"
        );
        assert!(!line.contains("never answered"), "{line}");
        assert!(!line.contains("was there to try"), "{line}");
        for row in nudged(dir.path()) {
            assert_eq!(
                row.outcome,
                crate::cli::nudge_log::Outcome::Refused {
                    reason: "its input box was not empty".into()
                }
            );
        }
    }

    /// Tries held back for different reasons escalate naming the latest
    /// one's, and saying the earlier ones differed; an answer arriving
    /// late for an earlier attempt changes none of it.
    #[test]
    fn mixed_reasons_name_the_latest_and_say_they_differed() {
        let (dir, _record, mut d, first) = claimed_codex();
        let now = unsent_each(
            &mut d,
            first.clone(),
            &[
                Unsent::InputNotEmpty,
                Unsent::Held(Hold::Block),
                Unsent::InputUnreadable,
            ],
        );
        let notice = load(dir.path()).unwrap().notice.unwrap();
        assert!(
            notice.contains(
                "nothing was sent in 3 tries, the last because its screen was not a prompt \
                 clank can read and earlier ones for other reasons"
            ),
            "{notice}"
        );
        d.answer(
            &label(),
            &first,
            Answer::Unsent(Unsent::StaleWriter),
            now + 1,
        );
        assert_eq!(load(dir.path()).unwrap().notice.unwrap(), notice);
    }

    /// Every reason a transport gives for sending nothing is the one its
    /// escalation names, when all three tries gave it.
    #[test]
    fn each_reason_is_the_one_its_escalation_names() {
        let holds = [
            Hold::ConfigUnreadable,
            Hold::Binding,
            Hold::AutoOff,
            Hold::Delivering,
            Hold::Block,
            Hold::Question,
            Hold::Attendance,
            Hold::Contended,
        ];
        let all = [
            Unsent::StaleWriter,
            Unsent::NoFold,
            Unsent::Unanswered,
            Unsent::InputNotEmpty,
            Unsent::InputShell,
            Unsent::InputUnreadable,
            Unsent::ToolChanged,
            Unsent::NoRole,
            Unsent::NotCurrent,
            Unsent::NoPane,
            Unsent::KeysNotSent,
        ]
        .into_iter()
        .chain(holds.map(Unsent::Held));
        for why in all {
            let (dir, _record, mut d, attempt) = claimed_codex();
            unsent_each(&mut d, attempt, &[why; 3]);
            let notice = load(dir.path()).unwrap().notice.unwrap();
            assert!(
                notice.contains(&format!(
                    "nothing was sent in 3 tries because {}",
                    why.why()
                )),
                "{why:?}: {notice}"
            );
        }
    }

    /// Three typed nudges that found no pane escalate saying so, not that
    /// the transport never answered.
    #[test]
    fn nudges_that_found_no_pane_escalate_saying_so() {
        let (dir, _record, mut d, mut attempt) = claimed_codex();
        let mut now = IDLE_WAITS[0] + 1;
        for i in 0..UNAVAILABLE_LIMIT {
            d.answer(
                &label(),
                &attempt,
                Answer::NoPane("no pane named `agent`".into()),
                now,
            );
            if i + 1 < UNAVAILABLE_LIMIT {
                now += UNAVAILABLE_WAIT;
                attempt = dispatches(&d.due(now, |_, _| Gate::Go))[0].0.clone();
                now += 1;
            }
        }
        let notice = load(dir.path()).unwrap().notice.unwrap();
        assert!(
            notice.contains("nothing was sent in 3 tries because its pane could not be found"),
            "{notice}"
        );
    }

    /// A blind nudge held back at every check escalates naming why.
    #[test]
    fn a_blind_nudge_held_back_at_every_check_says_why() {
        enable(Tool::Codex, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.jsonl");
        let mut f = codex_facts(dir.path(), &missing, "session-one", true, false);
        f.blind_nudge = Some(600);
        let mut d = driver();
        d.reconcile(vec![f], 0);
        for _ in 0..FALLBACK_CHECKS {
            let now = d.next_due().unwrap();
            let acts = d.due(now, |_, _| Gate::Go);
            let attempt = dispatches(&acts)[0].0.clone();
            d.answer(
                &label(),
                &attempt,
                Answer::Unsent(Unsent::InputNotEmpty),
                now + 1,
            );
        }
        let notice = load(dir.path()).unwrap().notice.unwrap();
        assert!(
            notice.contains(
                "a blind nudge never found it ready to take one: nothing was sent in 5 tries \
                 because its input box was not empty"
            ),
            "{notice}"
        );
    }

    /// An attempt stored before reasons were kept loads with none, and
    /// its episode still escalates as a transport that was not there.
    #[test]
    fn an_attempt_stored_without_a_reason_loads() {
        let stored = r#"{"n":1,"claimed_at":0,"transport":"typed","target":"t1","tag":"x","started":null,"disposition":"unavailable"}"#;
        let a: Attempt = serde_json::from_str(stored).unwrap();
        assert_eq!(a.unsent, None);
        let e = Episode {
            attempts: vec![a],
            ..decide(
                None,
                &snap([started("t1"), failed("t1", "server_error")]),
                &ctx(0, HELPER, None),
            )
            .0
            .unwrap()
        };
        assert_eq!(not_sent(&e, Some(Transport::Typed)), None);
    }

    /// A typed send that found no pane to type into is a send that was not
    /// there to try, and the agent's state says why until it is bound
    /// again.
    #[test]
    fn a_typed_send_with_no_pane_says_why_until_a_relaunch() {
        let (dir, _record, mut d, attempt) = claimed_codex();
        let why = "its pane was not found: no pane named `agent` in /w's tab";
        d.answer(
            &label(),
            &attempt,
            Answer::NoPane(why.into()),
            IDLE_WAITS[0] + 1,
        );
        let state = crate::cli::agent_state::load(dir.path()).unwrap();
        assert_eq!(state.cannot_resume.as_deref(), Some(why));
        assert!(matches!(
            &nudged(dir.path()).last().unwrap().outcome,
            crate::cli::nudge_log::Outcome::Refused { reason } if reason == why
        ));
        assert_eq!(load(dir.path()).unwrap().state, State::Waiting);
        relaunched(&mut d, dir.path(), IDLE_WAITS[0] + 2);
        let state = crate::cli::agent_state::load(dir.path()).unwrap();
        assert_eq!(state.cannot_resume, None);
    }

    /// A Grok agent owing work is never typed into, whatever its record
    /// says, and its state says why.
    #[test]
    fn a_grok_agent_is_never_typed_into() {
        let dir = tempfile::tempdir().unwrap();
        let record = rollout(dir.path(), "1.0.62", DONE);
        let mut d = driver();
        d.reconcile(
            vec![facts(
                "grok",
                dir.path(),
                &record,
                "session-one",
                true,
                false,
            )],
            0,
        );
        for at in [IDLE_WAITS[0], IDLE_WAITS[0] + IDLE_WAITS[1]] {
            let acts = d.due(at, |_, _| Gate::Go);
            assert!(dispatches(&acts).is_empty(), "{acts:?}");
        }
        let state = crate::cli::agent_state::load(dir.path()).unwrap();
        assert_eq!(
            state.cannot_resume.as_deref(),
            Some(crate::cli::resume::NO_CANDIDATE)
        );
    }

    /// A claim is sent only by the transport it was claimed with, as the
    /// harness bound now still permits, and typed only into a pane the
    /// roster gives that harness: anything else is refused, and not sent
    /// another way.
    #[test]
    fn an_obsolete_claim_is_refused() {
        let (_dir, _record, mut d, attempt) = claimed_codex();
        assert!(d.may_send(&label(), &attempt, &live("master")).is_ok());
        for typing_into in [None, Some(Tool::Claude)] {
            let elsewhere = Live {
                typing_into,
                ..live("master")
            };
            assert_eq!(
                d.may_send(&label(), &attempt, &elsewhere),
                Err(Unsent::ToolChanged),
                "{typing_into:?}"
            );
        }
        let helper = Live {
            transport: Transport::Helper,
            ..live("master")
        };
        assert_eq!(
            d.may_send(&label(), &attempt, &helper),
            Err(Unsent::NotCurrent),
            "another way"
        );
        enable(Tool::Codex, None);
        assert!(
            d.may_send(&label(), &attempt, &live("master")).is_err(),
            "no longer resumed"
        );
    }

    /// The launch the test facts bind an agent to.
    fn first_launch() -> Bound {
        Bound {
            session: "session-one".into(),
            at: "2026-10-05T00:00:00Z".into(),
        }
    }

    /// The idle Codex agent in `dir`, bound again to the same session by a
    /// new launch.
    fn relaunched(d: &mut Driver, dir: &Path, now: u64) {
        let record = ["record.jsonl", "rollout.jsonl"]
            .map(|name| dir.join(name))
            .into_iter()
            .find(|p| p.exists())
            .unwrap();
        let mut f = codex_facts(dir, &record, "session-one", true, false);
        let mut session = serde_json::to_value(&f.session).unwrap();
        session["updated_at"] = format!("2026-10-06T00:00:{:02}Z", now % 60).into();
        f.session = serde_json::from_value(session).unwrap();
        d.reconcile(vec![f], now);
    }

    /// A relaunch of the same session recovers an agent its old launch left
    /// waiting for a person: the new binding retires the old episode, and
    /// the new launch is nudged on a fresh budget, its attempt numbers past
    /// the old one's, and the old launch's claim refused.
    #[test]
    fn a_relaunch_recovers_an_escalated_agent() {
        enable(Tool::Codex, None);
        let (dir, _record, mut d) = idle_codex();
        d.due(IDLE_WAITS[0], |_, _| Gate::Go);
        assert!(
            waiting_for_you(dir.path()).is_some(),
            "the old launch escalated"
        );
        relaunched(&mut d, dir.path(), IDLE_WAITS[0] + 1);
        assert_eq!(
            waiting_for_you(dir.path()),
            None,
            "the old escalation is retired"
        );
        enable(Tool::Codex, Some(Transport::Typed));
        let at = d.next_due().unwrap();
        let acts = d.due(at, |_, _| Gate::Go);
        let new = dispatches(&acts)[0].0.clone();
        assert_eq!(waiting_for_you(dir.path()), None);

        let (dir, _record, mut d, old) = claimed_codex();
        relaunched(&mut d, dir.path(), IDLE_WAITS[0] + 1);
        assert!(
            d.may_send(&label(), &old, &live("master")).is_err(),
            "the old launch's claim"
        );
        assert!(new.n >= 1 && old.n >= 1);
    }

    /// A restart keeps an episode of the same launch, budget and deadline
    /// as they were; one whose launch was replaced while no driver ran is
    /// retired, and the new launch is decided afresh.
    #[test]
    fn a_restart_tells_the_same_launch_from_a_replacement() {
        enable(Tool::Codex, None);
        let (dir, record, mut d) = idle_codex();
        d.due(IDLE_WAITS[0], |_, _| Gate::Go);
        let escalated = load(dir.path()).unwrap();
        assert_eq!(escalated.state, State::Escalated);
        drop(d);

        let mut d = driver();
        d.reconcile(
            vec![codex_facts(dir.path(), &record, "session-one", true, false)],
            IDLE_WAITS[0] + 1,
        );
        assert_eq!(
            load(dir.path()),
            Some(escalated),
            "the same launch, as it was"
        );
        drop(d);

        enable(Tool::Codex, Some(Transport::Typed));
        let mut d = driver();
        relaunched(&mut d, dir.path(), IDLE_WAITS[0] + 2);
        assert_eq!(waiting_for_you(dir.path()), None, "replaced while offline");
        let at = d.next_due().unwrap();
        assert_eq!(dispatches(&d.due(at, |_, _| Gate::Go)).len(), 1);
    }

    /// A relaunch during a hold, of the issued number or of the episode's
    /// storage, fences the old launch's claim at once and is applied when
    /// the hold ends.
    #[test]
    fn a_relaunch_during_a_hold_fences_the_claim_and_is_applied_after() {
        for hold in ["issued number", "episode storage"] {
            let (dir, _record, mut d, old) = claimed_codex();
            let repair = match hold {
                "issued number" => {
                    write_issued(dir.path(), "corrupt");
                    None
                }
                _ => Some(block_storage(dir.path())),
            };
            relaunched(&mut d, dir.path(), IDLE_WAITS[0] + 1);
            assert!(
                d.may_send(&label(), &old, &live("master")).is_err(),
                "{hold}"
            );
            match repair {
                None => write_issued(dir.path(), old.n),
                Some(blocked) => unblock_storage(blocked, dir.path()),
            }
            relaunched(&mut d, dir.path(), IDLE_WAITS[0] + 1);
            let ep = load(dir.path()).unwrap();
            assert_ne!(
                ep.bound,
                Some(first_launch()),
                "{hold}: the new launch's episode"
            );
            assert!(ep.attempts.is_empty(), "{hold}");
        }
    }

    /// A claim's launch, as the agent's config states it at the send, must
    /// still be the claim's: a relaunch already on disk refuses it before
    /// any fold has seen it.
    #[test]
    fn a_relaunch_on_disk_refuses_the_old_claim() {
        let (_dir, _record, mut d, attempt) = claimed_codex();
        let elsewhere = Live {
            bound: Some(Bound {
                at: "2026-10-06T00:00:00Z".into(),
                ..first_launch()
            }),
            ..live("master")
        };
        assert!(d.may_send(&label(), &attempt, &elsewhere).is_err());
    }

    /// An episode stored before launches were told apart is kept as it
    /// is, its spent attempts and latches with it: no new budget for want
    /// of a field.
    #[test]
    fn a_legacy_episode_keeps_its_budget() {
        let (dir, record, mut d, _) = claimed_codex();
        let mut ep = load(dir.path()).unwrap();
        ep.bound = None;
        store(dir.path(), Some(&ep)).unwrap();
        drop(d);
        d = driver();
        d.reconcile(
            vec![codex_facts(dir.path(), &record, "session-one", true, false)],
            IDLE_WAITS[0] + 1,
        );
        let after = load(dir.path()).unwrap();
        assert_eq!(
            (after.opened_by, after.attempts),
            (ep.opened_by, ep.attempts)
        );
    }

    const WARN: u64 = 2400;
    const NUDGE: u64 = 300;
    const ITEM: &str = r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"T","item":{"type":"CommandExecution"}}}"#;

    /// A Codex agent owing work, its turn `t1` running, watched for stalls.
    fn stalling(stall: Stall) -> (tempfile::TempDir, PathBuf, Driver, Facts) {
        enable(Tool::Codex, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.jsonl");
        append(&record, &[&line(STARTED, "t1"), &line(ITEM, "t1")]);
        written_at(&record, 0);
        let f = Facts {
            stall: Some(stall),
            ..codex_facts(dir.path(), &record, "session-one", true, false)
        };
        let mut d = driver();
        d.reconcile(vec![f.clone()], 0);
        (dir, record, d, f)
    }

    /// Date `record`'s last write: the clock its silence is read from.
    fn written_at(record: &Path, secs: u64) {
        std::fs::File::options()
            .write(true)
            .open(record)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }

    const ON: Stall = Stall {
        warn: WARN,
        nudge: Some(NUDGE),
    };

    fn warnings(dir: &Path) -> Vec<crate::cli::nudge_log::Outcome> {
        nudged(dir)
            .into_iter()
            .filter(|r| r.trigger == crate::cli::nudge_log::Trigger::Stall)
            .map(|r| r.outcome)
            .filter(|o| matches!(o, crate::cli::nudge_log::Outcome::Warned { .. }))
            .collect()
    }

    fn go(d: &mut Driver, now: u64) -> Vec<Act> {
        d.due(now, |_, _| Gate::Go)
    }

    /// A running turn's silent record is warned about at `stall_warn` and
    /// nudged `stall_nudge` after the warning, once; a warning that comes
    /// late moves the nudge with it.
    #[test]
    fn a_silent_running_turn_is_warned_then_nudged_once() {
        use crate::cli::agent_state::{Nudge, load as published};
        use crate::cli::nudge_log::Outcome as Said;
        let (dir, _record, mut d, _) = stalling(ON);
        assert_eq!(d.next_due(), Some(WARN));
        assert!(go(&mut d, WARN - 1).is_empty());
        assert!(warnings(dir.path()).is_empty());
        let late = WARN + 100;
        assert!(dispatches(&go(&mut d, late)).is_empty());
        assert_eq!(
            warnings(dir.path()),
            [Said::Warned {
                silent: late,
                nudge_in: Some(NUDGE)
            }]
        );
        assert_eq!(
            published(dir.path()).unwrap().nudge,
            Nudge::Silent {
                since: 0,
                at: Some(late + NUDGE)
            }
        );
        assert!(dispatches(&go(&mut d, late + NUDGE - 1)).is_empty());
        let acts = go(&mut d, late + NUDGE);
        let [(attempt, _)] = dispatches(&acts)[..] else {
            panic!("{acts:?}");
        };
        let attempt = attempt.clone();
        let [Act::Dispatch { text, tag, .. }] = acts.as_slice() else {
            panic!("{acts:?}");
        };
        assert_eq!(text, &stall_text(tag));
        assert!(
            d.may_send(&label(), &attempt, &live("master")).is_ok(),
            "sendable"
        );
        d.answer(
            &label(),
            &attempt,
            Answer::Submitted { started: None },
            late + NUDGE + 1,
        );
        assert!(dispatches(&go(&mut d, late + NUDGE + 10_000)).is_empty());
        assert_eq!(load(dir.path()).unwrap().state, State::Escalated);
        assert_eq!(warnings(dir.path()).len(), 1);
    }

    /// Record growth before the warning or before the nudge starts a new
    /// quiet period from the moment it was written, and the record is read
    /// before a warning is given.
    #[test]
    fn record_growth_rearms_the_stall() {
        let (dir, record, mut d, f) = stalling(ON);
        append(&record, &[&line(ITEM, "t1")]);
        written_at(&record, WARN);
        d.reconcile(vec![f], WARN);
        go(&mut d, WARN);
        assert!(warnings(dir.path()).is_empty(), "growth no watch reported");
        assert_eq!(d.next_due(), Some(2 * WARN));

        let (dir, record, mut d, _) = stalling(ON);
        append(&record, &[&line(ITEM, "t1")]);
        written_at(&record, 1000);
        touched(&mut d, &record, 1000);
        assert!(go(&mut d, WARN).is_empty());
        assert!(warnings(dir.path()).is_empty(), "growth before the warning");
        assert!(
            load(dir.path()).is_none(),
            "an unwarned period is not written"
        );
        assert_eq!(d.next_due(), Some(1000 + WARN));
        go(&mut d, 1000 + WARN);
        assert_eq!(warnings(dir.path()).len(), 1);
        append(&record, &[&line(ITEM, "t1")]);
        written_at(&record, 1000 + WARN + 1);
        touched(&mut d, &record, 1000 + WARN + 1);
        assert!(dispatches(&go(&mut d, 1000 + WARN + NUDGE)).is_empty());
        assert_eq!(d.next_due(), Some(1000 + WARN + 1 + WARN));
    }

    /// A monitor restarted after the warning, or after the nudge, repeats
    /// neither; an indeterminate send is never sent again.
    #[test]
    fn a_restart_repeats_no_stage_and_an_unknown_send_is_not_repeated() {
        let (dir, _record, mut d, f) = stalling(ON);
        go(&mut d, WARN);
        let mut d = driver();
        d.reconcile(vec![f.clone()], WARN + 1);
        assert!(dispatches(&go(&mut d, WARN + 1)).is_empty());
        assert_eq!(warnings(dir.path()).len(), 1, "warned once");
        let acts = go(&mut d, WARN + NUDGE);
        let attempt = dispatches(&acts)[0].0.clone();
        let mut d = driver();
        d.reconcile(vec![f.clone()], WARN + NUDGE + 1);
        assert!(dispatches(&go(&mut d, WARN + NUDGE + 10_000)).is_empty());
        assert_eq!(warnings(dir.path()).len(), 1);

        let (_dir, _record, mut d, f) = stalling(ON);
        go(&mut d, WARN);
        let acts = go(&mut d, WARN + NUDGE);
        let attempt2 = dispatches(&acts)[0].0.clone();
        d.answer(&label(), &attempt2, Answer::Indeterminate, WARN + NUDGE + 1);
        assert!(dispatches(&go(&mut d, WARN + NUDGE + 10_000)).is_empty());
        let mut d = driver();
        d.reconcile(vec![f], WARN + NUDGE + 2);
        assert!(dispatches(&go(&mut d, WARN + NUDGE + 20_000)).is_empty());
        assert_ne!(attempt, attempt2);
    }

    /// No stage for a turn that is not running silently with work owed and
    /// nothing in the way.
    #[test]
    fn a_stall_needs_a_running_unsuppressed_turn() {
        for how in [
            "interrupted",
            "attending",
            "auto off",
            "own block",
            "warn off",
        ] {
            let (dir, record, mut d, mut f) = stalling(ON);
            match how {
                "interrupted" => {
                    append(&record, &[&line(CODEX_ABORTED_T, "t1")]);
                    written_at(&record, 1);
                    touched(&mut d, &record, 1);
                }
                "attending" => f.attended = true,
                "auto off" => f.auto = false,
                "own block" => f.blocked_on = Some("q".into()),
                _ => f.stall = None,
            }
            d.reconcile(vec![f], 1);
            for now in [WARN, WARN + NUDGE, 10 * WARN] {
                assert!(dispatches(&go(&mut d, now)).is_empty(), "{how}");
            }
            assert!(warnings(dir.path()).is_empty(), "{how}");
        }
        let (dir, _record, mut d, _) = stalling(Stall {
            warn: WARN,
            nudge: None,
        });
        for now in [WARN, WARN + NUDGE, 10 * WARN] {
            assert!(dispatches(&go(&mut d, now)).is_empty(), "nudge off");
        }
        assert_eq!(
            warnings(dir.path()),
            [crate::cli::nudge_log::Outcome::Warned {
                silent: WARN,
                nudge_in: None
            }]
        );
        assert_eq!(d.next_due(), None);
    }

    const CODEX_ABORTED_T: &str =
        r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"T"}}"#;

    /// The harness's own retry holds both stages.
    #[test]
    fn a_native_retry_holds_the_stall() {
        let dir = tempfile::tempdir().unwrap();
        let record = observed_path(dir.path());
        append(
            &record,
            &[
                r#"{"session":"ses_abcdef","turn":"started","id":"u1"}"#,
                r#"{"session":"ses_abcdef","turn":"retry"}"#,
            ],
        );
        enable(Tool::OpenCode, Some(Transport::Helper));
        let mut d = driver();
        d.reconcile(
            vec![Facts {
                stall: Some(ON),
                ..facts("opencode", dir.path(), &record, "ses_abcdef", true, false)
            }],
            0,
        );
        for now in [WARN, WARN + NUDGE] {
            assert!(dispatches(&go(&mut d, now)).is_empty());
        }
        assert!(warnings(dir.path()).is_empty());
    }

    use crate::cli::agent_state::{Active, Case, HandsOff, View};
    use crate::cli::ledger::{Delivery, Entry, Ledger, Obligation, Since};

    fn entry(what: &str, obligation: Obligation, delivery: Delivery) -> Entry {
        Entry {
            identity: what.into(),
            kind: "message",
            what: what.into(),
            obligation,
            delivery,
        }
    }

    fn owed_at(what: &str, since: u64, delivery: Delivery) -> Entry {
        entry(
            what,
            Obligation::Owed {
                owed_since: Since::At(since),
            },
            delivery,
        )
    }

    fn ledger(entries: Vec<Entry>) -> Ledger {
        Ledger {
            entries,
            last_delivery: None,
        }
    }

    /// The published state as a reader at `now` sees it.
    fn shown(dir: &Path, now: u64) -> View {
        View::at(crate::cli::agent_state::load(dir).unwrap(), None, now)
    }

    fn case_of(dir: &Path) -> Option<Case> {
        crate::cli::agent_state::load(dir)
            .unwrap()
            .owed
            .map(|o| o.case)
    }

    /// Work a block withholds is not owed: alone it opens nothing, is not
    /// shown and is never nudged, whatever the record says. A message
    /// beside it is owed and is recovered.
    #[test]
    fn withheld_work_is_not_recovered_and_owed_work_beside_it_is() {
        let (dir, _record, mut d, f) = stalling(ON);
        let review = entry(
            "review of abc1234",
            Obligation::Withheld {
                by: vec!["claude/stork-retakes".into()],
            },
            Delivery::NotDelivered,
        );
        let withheld = Facts {
            ledger: ledger(vec![review.clone()]),
            ..f.clone()
        };
        d.reconcile(vec![withheld], 1);
        assert_eq!(d.next_due(), None);
        for now in [WARN, WARN + NUDGE, 100 * WARN] {
            assert!(dispatches(&go(&mut d, now)).is_empty());
            assert_eq!(shown(dir.path(), now).undelivered(now), None);
        }
        assert_eq!(case_of(dir.path()), None, "nothing owed is no case");
        assert!(warnings(dir.path()).is_empty());

        let with_message = Facts {
            ledger: ledger(vec![
                owed_at("message from claude", 5000, Delivery::NotDelivered),
                review,
            ]),
            ..f
        };
        d.reconcile(vec![with_message], 5000);
        assert_eq!(d.next_due(), Some(5000 + WARN));
        go(&mut d, 5000 + WARN);
        assert_eq!(dispatches(&go(&mut d, 5000 + WARN + NUDGE)).len(), 1);
    }

    /// A review request that reached the session, whose turn then failed
    /// on the provider's capacity, is still owed: the failed-turn path
    /// retries it, and its row never reads as undelivered.
    #[test]
    fn delivered_work_whose_turn_failed_is_still_recovered() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let f = Facts {
            stall: Some(ON),
            ledger: ledger(vec![owed_at("review of abc1234", 0, Delivery::Delivered)]),
            ..codex_facts(dir.path(), &rollout, "session-one", true, false)
        };
        let mut d = driver();
        d.reconcile(vec![f], 10);
        assert_eq!(case_of(dir.path()), Some(Case::Recovering));
        let wait = retries("server_overloaded")[0];
        let acts = go(&mut d, 10 + wait);
        let [Act::Dispatch { text, tag, .. }] = acts.as_slice() else {
            panic!("the failed turn is retried: {acts:?}");
        };
        assert_eq!(text, &wake_text(tag));
        for now in [10, 10 + wait, 100 * WARN] {
            let v = shown(dir.path(), now);
            assert_eq!(v.undelivered(now), None, "it was delivered");
            assert!(!v.line(now).contains("UNDELIVERED"));
        }
    }

    /// A presentation with its carrier holds recovery only inside its
    /// bound. When the carrier never answers, the delivery is over at its
    /// expiry with nothing else to mark the moment, and the agent is
    /// recovered as any agent with undelivered work is.
    #[test]
    fn a_carrier_that_never_answers_stops_being_a_delivery_at_its_expiry() {
        enable(Tool::Codex, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(DONE, "t1")]);
        const EXPIRES: u64 = 1060;
        let f = Facts {
            ledger: ledger(vec![owed_at(
                "message from claude",
                1000,
                Delivery::InFlight(EXPIRES),
            )]),
            ..codex_facts(dir.path(), &rollout, "session-one", true, false)
        };
        let mut d = driver();
        d.reconcile(vec![f.clone()], 1000);
        assert_eq!(case_of(dir.path()), Some(Case::BeingDelivered(EXPIRES)));
        assert_eq!(
            shown(dir.path(), 1000 + 10 * WARN).undelivered(1000 + 10 * WARN),
            Some("UNDELIVERED 6h · message from claude".into()),
            "a reader long past the bound does not take it for a delivery"
        );
        assert_eq!(shown(dir.path(), 1001).undelivered(1001), None);
        assert_eq!(
            d.next_due(),
            Some(EXPIRES),
            "the expiry itself is a deadline: no fold has to notice it"
        );
        assert!(dispatches(&go(&mut d, EXPIRES - 1)).is_empty());
        assert_eq!(case_of(dir.path()), Some(Case::BeingDelivered(EXPIRES)));

        assert!(dispatches(&go(&mut d, EXPIRES)).is_empty());
        assert_eq!(
            case_of(dir.path()),
            Some(Case::Recovering),
            "past its bound it is not being delivered"
        );
        let due = d.next_due().expect("a nudge is scheduled");
        let mut sent = dispatches(&go(&mut d, due)).len();
        if sent == 0 {
            let due = d.next_due().expect("still scheduled");
            sent = dispatches(&go(&mut d, due)).len();
        }
        assert_eq!(sent, 1, "and it is nudged");

        // Past the bound, a record event alone is decided as recovery:
        // no deadline has to have cleared the delivery first.
        let moved = tempfile::tempdir().unwrap();
        crate::agent_store::state::tests::bind_session(moved.path(), &f.session);
        let mut d = driver();
        let there = Facts {
            agent_dir: moved.path().to_path_buf(),
            ..f.clone()
        };
        d.reconcile(vec![there], 1000);
        assert_eq!(case_of(moved.path()), Some(Case::BeingDelivered(EXPIRES)));
        touched(&mut d, &rollout, EXPIRES + 1);
        assert_eq!(case_of(moved.path()), Some(Case::Recovering));
        go(&mut d, EXPIRES + 1);
        assert!(
            d.next_due().is_some_and(|at| at > EXPIRES + 1),
            "and its nudge is scheduled, not held"
        );

        // The same facts met long after by a monitor that never saw the
        // delivery begin: an expired one holds nothing back.
        let fresh = tempfile::tempdir().unwrap();
        crate::agent_store::state::tests::bind_session(fresh.path(), &f.session);
        let mut d = driver();
        d.reconcile(
            vec![Facts {
                agent_dir: fresh.path().to_path_buf(),
                ..f
            }],
            EXPIRES + 500,
        );
        assert_eq!(case_of(fresh.path()), Some(Case::Recovering));
    }

    /// A turn that ended a moment ago is not activity, however recently
    /// its record moved: failed or completed, it is recovered at once.
    #[test]
    fn a_turn_that_just_ended_is_recovered_not_called_active() {
        enable(Tool::Codex, Some(Transport::Typed));
        for end in [DONE, FAILED] {
            let dir = tempfile::tempdir().unwrap();
            let rollout = dir.path().join("rollout.jsonl");
            append(&rollout, &[&line(STARTED, "t1"), &line(end, "t1")]);
            written_at(&rollout, 999);
            let f = Facts {
                stall: Some(ON),
                ..codex_facts(dir.path(), &rollout, "session-one", true, false)
            };
            let mut d = driver();
            d.reconcile(vec![f], 1000);
            assert_eq!(case_of(dir.path()), Some(Case::Recovering), "{end}");
            assert!(!shown(dir.path(), 1000).working(1000), "{end}");
            assert!(d.next_due().is_some_and(|at| at < 1000 + WARN), "{end}");
        }
    }

    /// While the harness retries a turn itself, the agent is active on
    /// that evidence and clank sends nothing.
    #[test]
    fn a_native_retry_is_activity_clank_does_not_nudge_over() {
        let dir = tempfile::tempdir().unwrap();
        let record = observed_path(dir.path());
        append(
            &record,
            &[
                r#"{"session":"ses_abcdef","turn":"started","id":"u1"}"#,
                r#"{"session":"ses_abcdef","turn":"retry"}"#,
            ],
        );
        written_at(&record, 0);
        enable(Tool::OpenCode, Some(Transport::Helper));
        let mut d = driver();
        d.reconcile(
            vec![Facts {
                stall: Some(ON),
                ..facts("opencode", dir.path(), &record, "ses_abcdef", true, false)
            }],
            0,
        );
        for now in [0, WARN, WARN + NUDGE, 50 * WARN] {
            assert!(dispatches(&go(&mut d, now)).is_empty());
            assert_eq!(
                case_of(dir.path()),
                Some(Case::Active(Active::NativeRetry)),
                "{now}"
            );
        }
        assert!(
            shown(dir.path(), WARN)
                .line(WARN)
                .contains("retrying itself")
        );
    }

    /// A monitor restarted at forty minutes of silence, under a
    /// forty-five minute threshold, still nudges at forty-five: the
    /// silence is the record's and the owed item's, never the monitor's.
    #[test]
    fn a_monitor_restart_does_not_reset_the_silence() {
        const T0: u64 = 50_000;
        for restart in [T0 + WARN - 400, T0 + WARN, T0 + WARN + 10] {
            enable(Tool::Codex, Some(Transport::Typed));
            let dir = tempfile::tempdir().unwrap();
            let record = dir.path().join("record.jsonl");
            append(&record, &[&line(STARTED, "t1"), &line(ITEM, "t1")]);
            written_at(&record, T0);
            let f = Facts {
                stall: Some(ON),
                ledger: ledger(vec![owed_at(
                    "message from claude",
                    T0 - 9000,
                    Delivery::NotDelivered,
                )]),
                ..codex_facts(dir.path(), &record, "session-one", true, false)
            };
            let mut first = driver();
            first.reconcile(vec![f.clone()], T0 + 5);
            assert_eq!(first.next_due(), Some(T0 + WARN));
            let before = restart.min(T0 + WARN + 9);
            assert!(dispatches(&go(&mut first, before)).is_empty());
            drop(first);

            let mut second = driver();
            second.reconcile(vec![f], restart);
            assert!(
                dispatches(&go(&mut second, restart.max(T0 + WARN))).is_empty(),
                "{restart}: warned, not yet nudged"
            );
            assert_eq!(warnings(dir.path()).len(), 1, "{restart}: warned once");
            let nudge_at = second.next_due().expect("the nudge is scheduled");
            assert!(
                nudge_at <= T0 + WARN + NUDGE + 10,
                "{restart}: the nudge is due {nudge_at}, not a window after the restart"
            );
            assert!(dispatches(&go(&mut second, nudge_at - 1)).is_empty());
            assert_eq!(dispatches(&go(&mut second, nudge_at)).len(), 1, "{restart}");
            assert_eq!(
                shown(dir.path(), nudge_at).state.since,
                T0 + 5,
                "{restart}: and the activity's age is the first monitor's"
            );
        }
    }

    /// An item no record dates is owed since an unknown moment: its age is
    /// shown as unknown, it is flagged only once the ledger has held it
    /// for the window, and the stall's silence is the record's alone.
    #[test]
    fn an_undated_item_is_never_aged_from_when_the_monitor_looked() {
        enable(Tool::Codex, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.jsonl");
        append(&record, &[&line(STARTED, "t1"), &line(ITEM, "t1")]);
        written_at(&record, 100);
        let f = Facts {
            stall: Some(ON),
            ledger: ledger(vec![entry(
                "promotion of next-plan",
                Obligation::Owed {
                    owed_since: Since::Unknown { held: 7000 },
                },
                Delivery::NotDelivered,
            )]),
            ..codex_facts(dir.path(), &record, "session-one", true, false)
        };
        let mut d = driver();
        d.reconcile(vec![f], 90_000);
        assert_eq!(
            d.next_due(),
            Some(100 + WARN),
            "silent since the record's last write, not since this monitor looked"
        );
        let v = shown(dir.path(), 90_000);
        assert_eq!(v.owed.as_ref().unwrap().age, None, "unknown, not 83000");
        assert_eq!(
            v.undelivered(90_000).as_deref(),
            Some("UNDELIVERED age unknown · promotion of next-plan")
        );
        assert_eq!(
            shown(dir.path(), 7000 + WARN - 1).undelivered(7000 + WARN - 1),
            None
        );
    }

    /// Each reason to keep hands off is the agent's case, is said in its
    /// line, and is never nudged over, whatever its record shows and
    /// however long it is left.
    #[test]
    fn every_hands_off_reason_is_shown_and_never_nudged() {
        for (reason, expect, said) in [
            ("auto off", HandsOff::AutoOff, "auto off"),
            ("own question", HandsOff::Asking, "asking"),
            (
                "own block",
                HandsOff::Blocked("which".into()),
                "waiting on its block which",
            ),
            ("attending", HandsOff::Attending, "attended"),
            ("interrupted", HandsOff::Interrupted, "interrupted"),
            (
                "cannot resume",
                HandsOff::CannotResume(crate::cli::resume::NO_CANDIDATE.into()),
                crate::cli::resume::NO_CANDIDATE,
            ),
            (
                "stall off",
                HandsOff::StallWarnOff,
                "`recovery.stall_warn` is off",
            ),
            (
                "nudge off",
                HandsOff::StallNudgeOff,
                "`recovery.stall_nudge` is off",
            ),
        ] {
            let (dir, record, mut d, mut f) = stalling(ON);
            match reason {
                "auto off" => f.auto = false,
                "own question" => f.asking = true,
                "own block" => f.blocked_on = Some("which".into()),
                "attending" => f.attended = true,
                "interrupted" => {
                    append(&record, &[&line(CODEX_ABORTED_T, "t1")]);
                    written_at(&record, 1);
                    touched(&mut d, &record, 1);
                }
                "cannot resume" => enable(Tool::Codex, None),
                "stall off" => f.stall = None,
                _ => {
                    f.stall = Some(Stall {
                        warn: WARN,
                        nudge: None,
                    })
                }
            }
            d.reconcile(vec![f.clone()], 1);
            for now in [2, WARN, WARN + NUDGE, 10 * WARN] {
                assert!(dispatches(&go(&mut d, now)).is_empty(), "{reason} at {now}");
                d.reconcile(vec![f.clone()], now);
            }
            assert_eq!(
                case_of(dir.path()),
                Some(Case::HandsOff(expect)),
                "{reason}"
            );
            let line = shown(dir.path(), 10 * WARN).line(10 * WARN);
            assert!(line.contains(said), "{reason}: {line}");
            assert!(
                line.starts_with("UNDELIVERED"),
                "{reason}: owed and never delivered, so shouted: {line}"
            );
            assert!(!shown(dir.path(), 10 * WARN).working(10 * WARN), "{reason}");
            enable(Tool::Codex, Some(Transport::Typed));
        }
    }

    /// A budget that ran out is latched for a person: the case is hands
    /// off, with what the agent was told, and nothing more is sent.
    #[test]
    fn a_spent_budget_is_hands_off_with_its_reason() {
        enable(Tool::Codex, Some(Transport::Typed));
        let (dir, record, mut d) = idle_codex();
        let f = codex_facts(dir.path(), &record, "session-one", true, false);
        let mut now = 1;
        for _ in 0..8 {
            now = d.next_due().unwrap_or(now + 1).max(now + 1);
            for act in go(&mut d, now) {
                let Act::Dispatch { attempt, .. } = act else {
                    continue;
                };
                d.answer(&label(), &attempt, Answer::Indeterminate, now + 1);
            }
            d.reconcile(vec![f.clone()], now + 2);
            now += 2;
        }
        let Some(Case::HandsOff(HandsOff::WaitingForYou(why))) = case_of(dir.path()) else {
            panic!("{:?}", case_of(dir.path()));
        };
        assert!(why.contains("waiting for you"), "{why}");
        assert_eq!(d.next_due(), None);
        let line = shown(dir.path(), now).line(now);
        assert!(
            line.contains("waiting for you") && line.contains(&why),
            "{line}"
        );
        assert!(dispatches(&go(&mut d, now + 100 * WARN)).is_empty());
    }

    /// The ledger never nudges: one silence, however many times it is
    /// folded, read and looked at, gets the one nudge its episode sends.
    #[test]
    fn one_silence_is_nudged_by_one_owner() {
        let (dir, record, mut d, f) = stalling(ON);
        let mut sent = 0;
        for now in (0..=WARN + NUDGE + 3000).step_by(50) {
            sent += dispatches(&d.reconcile(vec![f.clone()], now)).len();
            sent += dispatches(&touched(&mut d, &record, now)).len();
            for act in go(&mut d, now) {
                let Act::Dispatch { attempt, .. } = act else {
                    continue;
                };
                sent += 1;
                d.answer(&label(), &attempt, Answer::Submitted { started: None }, now);
            }
        }
        assert_eq!(sent, 1);
        assert_eq!(warnings(dir.path()).len(), 1);
    }

    /// Every agent that is owed something is in exactly the case its
    /// situation names, and ends where that case says it must: across how
    /// its last turn ended, whether its work was delivered, what a block
    /// withholds beside it, and every reason to keep hands off. An agent
    /// nothing holds is never hands off, unless its turn was interrupted,
    /// and left alone it is nudged; one that is held is held for exactly
    /// the reason given, and is never nudged.
    ///
    /// A registered wait is not an axis: recovery is told nothing of one,
    /// so none can stand in for a case.
    #[test]
    fn an_owed_agent_is_always_in_one_of_the_four_cases() {
        use crate::cli::agent_state::Nudge;
        const NOW: u64 = 10_000;
        let records: [(&str, Vec<String>); 6] = [
            ("running", vec![line(STARTED, "t1"), line(ITEM, "t1")]),
            ("completed", vec![line(STARTED, "t1"), line(DONE, "t1")]),
            ("failed", vec![line(STARTED, "t1"), line(FAILED, "t1")]),
            (
                "interrupted",
                vec![line(STARTED, "t1"), line(CODEX_ABORTED_T, "t1")],
            ),
            ("no turn", vec![]),
            ("unreadable", vec![]),
        ];
        let deliveries = [
            Delivery::NotDelivered,
            Delivery::InFlight(NOW + 60),
            Delivery::InFlight(NOW - 1),
            Delivery::Delivered,
        ];
        let holds = [
            "none",
            "auto off",
            "own question",
            "own block",
            "attending",
            "no transport",
            "stall off",
            "nudge off",
            "blind nudge on",
        ];
        let cannot_resume = || {
            Case::HandsOff(HandsOff::CannotResume(
                crate::cli::resume::NO_CANDIDATE.into(),
            ))
        };
        // The case at the first look, and where it must have settled once
        // every deadline is met: `None` for a nudge sent.
        let expected = |outcome: &str, delivery: Delivery, hold: &str| -> (Case, Option<Case>) {
            let held = |why: HandsOff| (Case::HandsOff(why.clone()), Some(Case::HandsOff(why)));
            match hold {
                "auto off" => return held(HandsOff::AutoOff),
                "own question" => return held(HandsOff::Asking),
                "own block" => return held(HandsOff::Blocked("q".into())),
                "attending" => return held(HandsOff::Attending),
                _ => {}
            }
            if outcome == "interrupted" {
                return held(HandsOff::Interrupted);
            }
            let settled = match (outcome, hold) {
                ("unreadable", "blind nudge on") => None,
                ("unreadable", _) => Some(Case::HandsOff(HandsOff::BlindNudgeOff)),
                ("running", "stall off") => Some(Case::HandsOff(HandsOff::StallWarnOff)),
                (_, "no transport") => Some(cannot_resume()),
                ("running", "nudge off") => Some(Case::HandsOff(HandsOff::StallNudgeOff)),
                _ => None,
            };
            let first = match (outcome, hold) {
                _ if delivery == Delivery::InFlight(NOW + 60) => Case::BeingDelivered(NOW + 60),
                ("unreadable", "blind nudge on") => Case::Recovering,
                ("unreadable", _) => Case::HandsOff(HandsOff::BlindNudgeOff),
                ("running", "stall off") => Case::HandsOff(HandsOff::StallWarnOff),
                ("running", _) => Case::Active(Active::Turn),
                (_, "no transport") => cannot_resume(),
                _ => Case::Recovering,
            };
            (first, settled)
        };
        let mut seen = std::collections::HashSet::new();
        let mut nudged = 0;
        for (outcome, lines) in &records {
            for delivery in deliveries {
                for withheld_beside in [false, true] {
                    for hold in holds {
                        let dir = tempfile::tempdir().unwrap();
                        let record = dir.path().join("record.jsonl");
                        if *outcome != "unreadable" {
                            std::fs::write(&record, "").unwrap();
                            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
                            append(&record, &lines);
                            written_at(&record, NOW - 10);
                        }
                        enable(
                            Tool::Codex,
                            (hold != "no transport").then_some(Transport::Typed),
                        );
                        let mut entries = vec![owed_at("message from claude", NOW - 20, delivery)];
                        if withheld_beside {
                            entries.push(entry(
                                "review of abc1234",
                                Obligation::Withheld {
                                    by: vec!["b".into()],
                                },
                                Delivery::NotDelivered,
                            ));
                        }
                        let f = Facts {
                            auto: hold != "auto off",
                            asking: hold == "own question",
                            blocked_on: (hold == "own block").then(|| "q".to_string()),
                            attended: hold == "attending",
                            stall: match hold {
                                "stall off" => None,
                                "nudge off" => Some(Stall {
                                    warn: WARN,
                                    nudge: None,
                                }),
                                _ => Some(ON),
                            },
                            blind_nudge: (hold == "blind nudge on").then_some(600),
                            ledger: ledger(entries),
                            ..codex_facts(dir.path(), &record, "session-one", true, false)
                        };
                        let which =
                            format!("{outcome} / {delivery:?} / {withheld_beside} / {hold}");
                        let (first, settles) = expected(outcome, delivery, hold);
                        let mut d = driver();
                        let mut sent = dispatches(&d.reconcile(vec![f.clone()], NOW)).len();
                        let state = crate::cli::agent_state::load(dir.path()).unwrap();
                        let owing = state.owed.clone().unwrap_or_else(|| panic!("{which}"));
                        assert_eq!(owing.case, first, "{which}");
                        if owing.case == Case::Recovering {
                            assert!(
                                matches!(
                                    state.nudge,
                                    Nudge::At(_)
                                        | Nudge::InFlight
                                        | Nudge::Silent { at: Some(_), .. }
                                ),
                                "{which}: recovering with nothing scheduled: {:?}",
                                state.nudge
                            );
                        }
                        if matches!(owing.case, Case::Recovering | Case::Active(_))
                            && hold != "no transport"
                        {
                            assert!(
                                d.next_due().is_some(),
                                "{which}: {:?} with no look due",
                                owing.case
                            );
                        }
                        assert_ne!(
                            owing.case,
                            Case::HandsOff(HandsOff::WaitingForYou(NOTHING_DUE.into())),
                            "{which}"
                        );
                        seen.insert(std::mem::discriminant(&owing.case));

                        let mut now = NOW;
                        for _ in 0..12 {
                            let Some(due) = d.next_due() else {
                                break;
                            };
                            now = due.max(now);
                            sent += dispatches(&go(&mut d, now)).len();
                            if sent > 0 {
                                break;
                            }
                        }
                        match settles {
                            None => {
                                assert_eq!(sent, 1, "{which}: nothing holds it, so it is nudged");
                                nudged += 1;
                            }
                            Some(reason) => {
                                assert_eq!(sent, 0, "{which}: hands off is never nudged");
                                assert_eq!(case_of(dir.path()), Some(reason), "{which}");
                                assert_eq!(d.next_due(), None, "{which}: and nothing is pending");
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(seen.len(), 4, "every case is reached");
        assert!(nudged > 0);
    }

    /// The row and the nudge are read from one standing: whatever case an
    /// agent is published in, the same look's decision acted on it. An
    /// interrupted turn is the reason that used to be known to the row and
    /// not to the gate.
    #[test]
    fn the_published_case_is_the_standing_the_decision_acted_on() {
        enable(Tool::Codex, Some(Transport::Typed));
        let (dir, record, mut d) = idle_codex();
        let f = codex_facts(dir.path(), &record, "session-one", true, false);
        assert_eq!(case_of(dir.path()), Some(Case::Recovering));
        let due = d.next_due().expect("an idle nudge is scheduled");

        append(
            &record,
            &[&line(STARTED, "t2"), &line(CODEX_ABORTED_T, "t2")],
        );
        touched(&mut d, &record, 5);
        assert_eq!(
            case_of(dir.path()),
            Some(Case::HandsOff(HandsOff::Interrupted))
        );
        assert_eq!(d.next_due(), None, "held by the same reason the row gives");
        assert!(dispatches(&go(&mut d, due + 10_000)).is_empty());

        for (hold, reason) in [
            ("auto off", HandsOff::AutoOff),
            ("attending", HandsOff::Attending),
        ] {
            let (dir, record, mut d) = idle_codex();
            let mut held = f.clone();
            held.agent_dir = dir.path().to_path_buf();
            held.session.transcript = Some(record.display().to_string());
            match hold {
                "auto off" => held.auto = false,
                _ => held.attended = true,
            }
            d.reconcile(vec![held], 2);
            assert_eq!(case_of(dir.path()), Some(Case::HandsOff(reason)), "{hold}");
            assert_eq!(d.next_due(), None, "{hold}");
        }
    }

    /// An agent bound and never run sits at its prompt: its record is
    /// there and shows no turn. Owed work makes it an idle agent like any
    /// other, nudged after the settle time and again on the idle budget,
    /// and a turn of its own ends the episode.
    #[test]
    fn an_agent_that_never_ran_a_turn_is_recovered_at_its_prompt() {
        enable(Tool::Codex, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.jsonl");
        std::fs::write(&record, "").unwrap();
        written_at(&record, 0);
        let f = Facts {
            stall: Some(ON),
            ..codex_facts(dir.path(), &record, "session-one", true, false)
        };
        let mut d = driver();
        d.reconcile(vec![f.clone()], 10);
        assert_eq!(case_of(dir.path()), Some(Case::Recovering));
        assert_eq!(d.next_due(), Some(10 + IDLE_WAITS[0]));
        assert!(dispatches(&go(&mut d, 10 + IDLE_WAITS[0] - 1)).is_empty());
        let acts = go(&mut d, 10 + IDLE_WAITS[0]);
        let [
            Act::Dispatch {
                attempt,
                text,
                tag,
                target,
                ..
            },
        ] = acts.as_slice()
        else {
            panic!("nudged at its prompt: {acts:?}");
        };
        assert_eq!((text, target.as_str()), (&nudge_text(tag), AT_PROMPT));
        assert!(
            d.may_send(&label(), attempt, &live("master")).is_ok(),
            "sendable"
        );

        append(&record, &[&line(STARTED, "t1")]);
        written_at(&record, 200);
        touched(&mut d, &record, 200);
        assert!(
            d.may_send(&label(), attempt, &live("master")).is_err(),
            "a turn that began since the claim takes it back"
        );
    }

    /// An agent whose recovery `ended` its first turn, with clank's attempt
    /// at `sent` answered as having started `t2`, and `t2` open in the
    /// record since `began`: the driver, the facts, and that attempt.
    fn attempt_turn_open(
        ended: &str,
        began: u64,
    ) -> (tempfile::TempDir, PathBuf, Driver, Facts, u64) {
        enable(Tool::Codex, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.jsonl");
        append(&record, &[&line(STARTED, "t1"), &line(ended, "t1")]);
        written_at(&record, 0);
        let f = Facts {
            stall: Some(ON),
            ..codex_facts(dir.path(), &record, "session-one", true, false)
        };
        let mut d = driver();
        d.reconcile(vec![f.clone()], 0);
        let sent = d.next_due().expect("an attempt is scheduled");
        let acts = go(&mut d, sent);
        let [(attempt, "t1")] = dispatches(&acts)[..] else {
            panic!("{acts:?}");
        };
        let attempt = attempt.clone();
        d.answer(
            &label(),
            &attempt,
            Answer::Submitted {
                started: Some("t2".into()),
            },
            sent + 1,
        );
        append(&record, &[&line(STARTED, "t2")]);
        written_at(&record, began);
        touched(&mut d, &record, began);
        assert_eq!(load(dir.path()).unwrap().state, State::Running);
        (dir, record, d, f, sent)
    }

    /// A turn clank's own retry or nudge started is watched like any open
    /// turn, by the episode that started it. While its record moves inside
    /// the stall window the agent is working; once it has been silent for
    /// the window it is warned of, then nudged once, by that same episode
    /// on its own attempt count; and a nudge nobody answers for latches it
    /// for a person. A live episode is never, by itself, recovery.
    #[test]
    fn a_turn_clanks_own_attempt_started_cannot_go_silent_unnoticed() {
        for ended in [FAILED, DONE] {
            let (dir, record, mut d, f, sent) = attempt_turn_open(ended, 400);
            let opened_by = load(dir.path()).unwrap().opened_by;
            assert_eq!(
                case_of(dir.path()),
                Some(Case::Active(Active::Turn)),
                "{ended}"
            );
            assert_eq!(
                d.next_due(),
                Some(400 + WARN),
                "{ended}: the window is its deadline"
            );

            // Its record moves: the window starts again from that write.
            append(&record, &[&line(ITEM, "t2")]);
            written_at(&record, 1000);
            touched(&mut d, &record, 1007);
            assert_eq!(
                d.next_due(),
                Some(1000 + WARN),
                "{ended}: from the write, not from when it was read"
            );
            assert!(dispatches(&go(&mut d, 1000 + WARN - 1)).is_empty());
            assert!(warnings(dir.path()).is_empty());

            assert!(dispatches(&go(&mut d, 1000 + WARN)).is_empty(), "{ended}");
            assert_eq!(
                warnings(dir.path()).len(),
                1,
                "{ended}: warned at the window"
            );
            assert_eq!(case_of(dir.path()), Some(Case::Recovering), "{ended}");
            assert_eq!(d.next_due(), Some(1000 + WARN + NUDGE));
            let line = shown(dir.path(), 1000 + WARN).line(1000 + WARN);
            assert!(
                line.contains("silent 40m — nudging in 5m"),
                "{ended}: {line}"
            );
            assert!(
                !shown(dir.path(), 1000 + WARN).working(1000 + WARN),
                "{ended}"
            );

            d.reconcile(vec![f.clone()], 1000 + WARN + 10);
            assert!(dispatches(&go(&mut d, 1000 + WARN + NUDGE - 1)).is_empty());
            let acts = go(&mut d, 1000 + WARN + NUDGE);
            let [
                Act::Dispatch {
                    attempt,
                    text,
                    tag,
                    target,
                    ..
                },
            ] = acts.as_slice()
            else {
                panic!("{ended}: nudged once the window and the delay have passed: {acts:?}");
            };
            assert_eq!((text, target.as_str()), (&stall_text(tag), "t2"), "{ended}");
            assert_eq!(
                attempt.opened_by, opened_by,
                "{ended}: the same episode's attempt"
            );
            assert_eq!(
                load(dir.path()).unwrap().attempts.len(),
                2,
                "{ended}: counted with the attempt that started the turn"
            );
            assert!(
                d.may_send(&label(), attempt, &live("master")).is_ok(),
                "{ended}: sendable"
            );

            let attempt = attempt.clone();
            d.answer(
                &label(),
                &attempt,
                Answer::Submitted { started: None },
                1000 + WARN + NUDGE + 1,
            );
            let mut now = 1000 + WARN + NUDGE + 1;
            while let Some(due) = d.next_due() {
                now = due.max(now + 1);
                assert!(
                    dispatches(&go(&mut d, now)).is_empty(),
                    "{ended}: nudged once"
                );
                d.reconcile(vec![f.clone()], now);
            }
            assert!(
                matches!(
                    case_of(dir.path()),
                    Some(Case::HandsOff(HandsOff::WaitingForYou(_)))
                ),
                "{ended}: {:?}",
                case_of(dir.path())
            );
            assert!(sent < 400, "the first attempt came before its turn");
        }
    }

    /// The silence nudge queues behind the turn it was sent over, so that
    /// turn ending is the nudge's turn about to begin, not someone taking
    /// the agent back. The episode that sent it keeps it through that end,
    /// whether the end and the nudge's start are read together or apart,
    /// and names the start as its own. When that turn goes silent too the
    /// same episode, its two attempts spent, leaves it to a person: no
    /// other episode opens to nudge again.
    #[test]
    fn a_queued_silence_nudge_stays_with_the_episode_that_sent_it() {
        for ended in [FAILED, DONE] {
            for together in [true, false] {
                let which = format!("{ended} / together {together}");
                let (dir, record, mut d, f, _) = attempt_turn_open(ended, 400);
                let owner = load(dir.path()).unwrap();
                go(&mut d, 400 + WARN);
                let acts = go(&mut d, 400 + WARN + NUDGE);
                let attempt = dispatches(&acts)[0].0.clone();
                let at = 400 + WARN + NUDGE + 1;
                d.answer(
                    &label(),
                    &attempt,
                    Answer::Submitted {
                        started: Some("t3".into()),
                    },
                    at,
                );
                let confirm_by = load(dir.path()).unwrap().wait.at();
                assert_eq!(confirm_by, Some(at - 1 + CONFIRM_WITHIN), "{which}");

                append(&record, &[&line(DONE, "t2")]);
                if !together {
                    written_at(&record, at);
                    touched(&mut d, &record, at);
                    let waiting = load(dir.path()).unwrap();
                    assert_eq!(
                        (waiting.state, waiting.attempts.len(), waiting.wait.at()),
                        (State::Dispatched, 2, confirm_by),
                        "{which}: the turn it queued behind ended, and it is still waited on"
                    );
                    d.reconcile(vec![f.clone()], at);
                    assert_eq!(load(dir.path()).unwrap().opened_by, owner.opened_by);
                }
                append(&record, &[&line(STARTED, "t3")]);
                written_at(&record, at);
                touched(&mut d, &record, at);
                let running = load(dir.path()).unwrap();
                assert_eq!(
                    (
                        running.kind,
                        running.opened_by.as_str(),
                        running.state,
                        running.attempts.len()
                    ),
                    (owner.kind, owner.opened_by.as_str(), State::Running, 2),
                    "{which}: the same episode, with both attempts spent"
                );
                assert_eq!(d.next_due(), Some(at + WARN), "{which}");

                assert!(dispatches(&go(&mut d, at + WARN)).is_empty(), "{which}");
                assert!(
                    dispatches(&go(&mut d, at + WARN + NUDGE)).is_empty(),
                    "{which}: not nudged a second time"
                );
                let Some(Case::HandsOff(HandsOff::WaitingForYou(why))) = case_of(dir.path()) else {
                    panic!("{which}: {:?}", case_of(dir.path()));
                };
                assert!(why.contains("silent again"), "{which}: {why}");
                let latched = load(dir.path()).unwrap();
                assert_eq!(
                    (latched.opened_by.as_str(), latched.attempts.len()),
                    (owner.opened_by.as_str(), 2),
                    "{which}"
                );
                assert_eq!(d.next_due(), None, "{which}");

                let later = at + 20 * WARN;
                assert!(dispatches(&d.reconcile(vec![f.clone()], later)).is_empty());
                assert!(
                    dispatches(&go(&mut d, later + 20 * WARN)).is_empty(),
                    "{which}"
                );
                let still = load(dir.path()).unwrap();
                assert_eq!(
                    (still.opened_by.as_str(), still.state, still.attempts.len()),
                    (owner.opened_by.as_str(), State::Escalated, 2),
                    "{which}: latched for good, by its one owner"
                );
            }
        }
    }

    /// The agent latched for a person on a turn clank's nudge started,
    /// and then that turn ends: on the provider's capacity, the ordinary
    /// way, or stopped. It is the episode's own turn, so its end is not
    /// somebody taking the agent back: the latch, the owner and both spent
    /// attempts stand, whether the same monitor reads the end or one that
    /// started after it was written. Only a turn the episode does not own
    /// ends it.
    #[test]
    fn a_latched_episodes_own_turn_ending_refunds_nothing() {
        for origin in [FAILED, DONE] {
            for end in [FAILED, DONE, CODEX_ABORTED_T] {
                for restarted in [false, true] {
                    let which = format!("{origin} / {end} / restarted {restarted}");
                    let (dir, record, mut d, f, _) = attempt_turn_open(origin, 400);
                    let owner = load(dir.path()).unwrap();
                    go(&mut d, 400 + WARN);
                    let acts = go(&mut d, 400 + WARN + NUDGE);
                    let attempt = dispatches(&acts)[0].0.clone();
                    let at = 400 + WARN + NUDGE + 1;
                    d.answer(
                        &label(),
                        &attempt,
                        Answer::Submitted {
                            started: Some("t3".into()),
                        },
                        at,
                    );
                    append(&record, &[&line(DONE, "t2"), &line(STARTED, "t3")]);
                    written_at(&record, at);
                    touched(&mut d, &record, at);
                    go(&mut d, at + WARN);
                    go(&mut d, at + WARN + NUDGE);
                    assert_eq!(load(dir.path()).unwrap().state, State::Escalated, "{which}");

                    let ends = at + WARN + NUDGE + 50;
                    append(&record, &[&line(end, "t3")]);
                    written_at(&record, ends);
                    let mut sent = 0;
                    if restarted {
                        d = driver();
                    } else {
                        sent += dispatches(&touched(&mut d, &record, ends)).len();
                    }
                    sent += dispatches(&d.reconcile(vec![f.clone()], ends + 1)).len();
                    while let Some(due) = d.next_due() {
                        sent += dispatches(&go(&mut d, due)).len();
                    }
                    sent += dispatches(&go(&mut d, ends + 50 * WARN)).len();
                    assert_eq!(sent, 0, "{which}: nothing more is sent");
                    let after = load(dir.path()).unwrap();
                    assert_eq!(
                        (
                            after.kind,
                            after.opened_by.as_str(),
                            after.state,
                            after.attempts.len()
                        ),
                        (owner.kind, owner.opened_by.as_str(), State::Escalated, 2),
                        "{which}: the same owner, latched, with nothing refunded"
                    );

                    append(&record, &[&line(STARTED, "t4")]);
                    written_at(&record, ends + 60 * WARN);
                    touched(&mut d, &record, ends + 60 * WARN);
                    assert_ne!(
                        load(dir.path()).map(|e| e.opened_by),
                        Some(owner.opened_by.clone()),
                        "{which}: a turn that is not its own ends it"
                    );
                }
            }
        }
    }

    /// Every way a turn can move under an episode, by whose turn it is. A
    /// turn the episode owns, the one it was opened for or one its attempt
    /// started, completing, failing, being stopped or going silent, leaves
    /// the same episode in charge with no attempt forgotten, whatever
    /// state it is in and whatever kind opened it. A turn it does not own
    /// starting ends it, and only then does another owner appear.
    #[test]
    fn an_episode_ends_only_on_a_turn_it_does_not_own() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Moves {
            OwnedCompletes,
            OwnedFails,
            OwnedIsStopped,
            OwnedGoesSilent,
            StrangerStarts,
        }
        let watched = |now, gate| Ctx {
            stall: Some(ON),
            period: Some("stall-1-9".into()),
            quiet_since: Some(100),
            ..owing(now, HELPER, gate)
        };
        let attempt = |n, disposition, started: Option<&str>| Attempt {
            n,
            claimed_at: 50,
            transport: Transport::Helper.name().into(),
            target: "t1".into(),
            tag: format!("clank-recovery-x-{n}"),
            started: started.map(str::to_string),
            disposition,
            unsent: None,
        };
        for kind in [Kind::Failed, Kind::Idle, Kind::Stall] {
            for state in [
                State::Waiting,
                State::Dispatched,
                State::Running,
                State::Escalated,
            ] {
                for moves in [
                    Moves::OwnedCompletes,
                    Moves::OwnedFails,
                    Moves::OwnedIsStopped,
                    Moves::OwnedGoesSilent,
                    Moves::StrangerStarts,
                ] {
                    let which = format!("{kind:?} / {state:?} / {moves:?}");
                    let mut s = snap([started("t1")]);
                    match kind {
                        Kind::Failed => s.apply(failed("t1", "server_error")),
                        Kind::Idle => s.apply(done("t1")),
                        _ => {}
                    }
                    // The newest turn it owns: the one its attempt started,
                    // or, with that attempt still out, the one it was sent
                    // over.
                    let (attempts, owned) = match state {
                        State::Dispatched => (vec![attempt(1, Disposition::Submitted, None)], "t1"),
                        _ => {
                            s.apply(started("t2"));
                            if state == State::Waiting {
                                s.apply(failed("t2", "server_error"));
                            }
                            (vec![attempt(1, Disposition::Started, Some("t2"))], "t2")
                        }
                    };
                    let class = match (state, kind) {
                        (State::Waiting, _) => "server_error",
                        (State::Escalated, _) | (_, Kind::Stall) => STALL,
                        (_, Kind::Idle) => IDLE,
                        _ => "server_error",
                    };
                    let before = Episode {
                        kind,
                        state,
                        attempts,
                        failed_turn: match state {
                            State::Waiting => "t2".into(),
                            _ => "t1".into(),
                        },
                        wait: match state {
                            State::Waiting => Wait::At(500),
                            State::Dispatched => Wait::At(50 + CONFIRM_WITHIN),
                            _ => Wait::Event,
                        },
                        notice: (state == State::Escalated).then(|| "latched".to_string()),
                        ..blank("owner".into(), "t1".into(), class.into(), &watched(0, None))
                    };
                    match moves {
                        Moves::OwnedCompletes => s.apply(ended(owned, Outcome::Completed)),
                        Moves::OwnedFails => s.apply(failed(owned, "billing_error")),
                        Moves::OwnedIsStopped => s.apply(ended(owned, Outcome::Interrupted)),
                        Moves::OwnedGoesSilent => {}
                        Moves::StrangerStarts => s.apply(started("x9")),
                    }
                    let mut ep = Some(before.clone());
                    for now in [60, 100 + WARN, 100 + WARN + NUDGE, 100 + 90 * WARN] {
                        ep = decide(ep, &s, &watched(now, None)).0;
                        ep = decide(ep, &s, &watched(now, GO)).0;
                        let Some(e) = &ep else {
                            panic!("{which}: an owed agent is left with no episode at {now}");
                        };
                        match moves {
                            Moves::StrangerStarts => assert_ne!(
                                e.opened_by, before.opened_by,
                                "{which}: a turn it does not own ends it"
                            ),
                            _ => {
                                assert_eq!(
                                    (e.opened_by.as_str(), e.kind),
                                    (before.opened_by.as_str(), before.kind),
                                    "{which}: its own turn moving opens no other owner at {now}"
                                );
                                assert!(
                                    e.attempts.len() >= before.attempts.len()
                                        && e.attempts[0].n == 1
                                        && e.live(),
                                    "{which}: nothing it spent is forgotten at {now}: {e:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// A silence nudge whose turn never starts keeps its confirmation
    /// bound through the end of the turn it queued behind, and is latched
    /// there as an attempt nobody saw start.
    #[test]
    fn a_queued_silence_nudge_that_never_starts_is_latched_at_its_bound() {
        let (dir, record, mut d, _f, _) = attempt_turn_open(FAILED, 400);
        go(&mut d, 400 + WARN);
        let acts = go(&mut d, 400 + WARN + NUDGE);
        let attempt = dispatches(&acts)[0].0.clone();
        let at = 400 + WARN + NUDGE;
        d.answer(
            &label(),
            &attempt,
            Answer::Submitted { started: None },
            at + 1,
        );
        append(&record, &[&line(DONE, "t2")]);
        written_at(&record, at + 2);
        touched(&mut d, &record, at + 2);
        assert_eq!(d.next_due(), Some(at + CONFIRM_WITHIN));
        assert!(dispatches(&go(&mut d, at + CONFIRM_WITHIN)).is_empty());
        let latched = load(dir.path()).unwrap();
        assert_eq!(
            (latched.state, latched.attempts.len()),
            (State::Escalated, 2)
        );
        assert_eq!(
            latched.attempts[1].disposition,
            Disposition::Indeterminate,
            "it may yet start: never replayed"
        );
    }

    /// The same custody where the harness names no turn to the transport
    /// and the nudge's turn is known by the tag in its text: from a failed
    /// turn's retry and from an idle nudge, with the end of the turn it
    /// queued behind read with its start or before it.
    #[test]
    fn a_queued_silence_nudge_is_known_by_its_tag() {
        let watched = |now, gate, since| Ctx {
            stall: Some(ON),
            period: Some(format!("stall-1-{since}")),
            quiet_since: Some(since),
            ..owing(now, HELPER, gate)
        };
        for (end, first) in [
            (failed("t1", "server_error"), retries("server_error")[0]),
            (done("t1"), IDLE_WAITS[0]),
        ] {
            for together in [true, false] {
                let which = format!("{end:?} / together {together}");
                let mut s = snap([started("t1"), end.clone()]);
                let ep = decide(None, &s, &watched(0, None, 0)).0;
                let ep = decide(ep, &s, &watched(first, GO, 0)).0.unwrap();
                let ep = submitted(ep, 1, Some("t2"), first + 1);
                s.apply(started("t2"));
                let ep = decide(Some(ep), &s, &watched(1000, None, 1000)).0;
                let ep = decide(ep, &s, &watched(1000 + WARN, GO, 1000)).0;
                let (ep, fx) = decide(ep, &s, &watched(1000 + WARN + NUDGE, GO, 1000));
                let [Effect::Dispatch { n: 2, tag, target }] = fx.as_slice() else {
                    panic!("{which}: {fx:?}");
                };
                assert_eq!(target, "t2", "{which}");
                let owner = ep.clone().unwrap();
                let at = 1000 + WARN + NUDGE + 1;
                let mut ep = Some(submitted(ep.unwrap(), 2, None, at));

                s.apply(ended("t2", Outcome::Completed));
                if !together {
                    ep = decide(ep, &s, &watched(at + 1, None, at)).0;
                    let waiting = ep.as_ref().unwrap();
                    assert_eq!(
                        (waiting.state, waiting.attempts.len(), waiting.wait.at()),
                        (State::Dispatched, 2, Some(at - 1 + CONFIRM_WITHIN)),
                        "{which}"
                    );
                }
                s.apply(Fact::Started {
                    id: "p9".into(),
                    text: Some(stall_text(tag)),
                });
                let ep = decide(ep, &s, &watched(at + 2, None, at + 2)).0;
                let running = ep.as_ref().unwrap();
                assert_eq!(
                    (
                        running.kind,
                        running.opened_by.as_str(),
                        running.state,
                        running.attempts.len(),
                        running.attempts[1].started.as_deref()
                    ),
                    (
                        owner.kind,
                        owner.opened_by.as_str(),
                        State::Running,
                        2,
                        Some("p9")
                    ),
                    "{which}"
                );
                let ep = decide(ep, &s, &watched(at + 2 + WARN, GO, at + 2)).0;
                let (ep, fx) = decide(ep, &s, &watched(at + 2 + WARN + NUDGE, GO, at + 2));
                assert!(fx.is_empty(), "{which}: not nudged a second time");
                assert!(
                    told(&ep).is_some_and(|t| t.contains("silent again")),
                    "{which}: {ep:?}"
                );
                assert_eq!(ep.as_ref().unwrap().attempts.len(), 2, "{which}");
                let (ep, fx) = decide(ep, &s, &watched(at + 90 * WARN, GO, at + 2));
                assert!(fx.is_empty(), "{which}");
                let ep = ep.unwrap();
                assert_eq!(
                    (ep.opened_by.as_str(), ep.state, ep.attempts.len()),
                    (owner.opened_by.as_str(), State::Escalated, 2),
                    "{which}: latched for good, by its one owner"
                );
            }
        }
    }

    /// The silence of a turn clank started is the record's, so a monitor
    /// restarted in the middle of it, before the warning or after, warns
    /// and nudges when the first would have.
    #[test]
    fn a_restart_does_not_reset_the_silence_of_a_turn_clank_started() {
        for ended in [FAILED, DONE] {
            for restart in [400 + WARN - 300, 400 + WARN + 20] {
                let (dir, _record, mut d, f, _) = attempt_turn_open(ended, 400);
                let which = format!("{ended} restarted at {restart}");
                if restart > 400 + WARN {
                    go(&mut d, 400 + WARN);
                    assert_eq!(warnings(dir.path()).len(), 1, "{which}");
                }
                drop(d);
                let mut d = driver();
                d.reconcile(vec![f], restart);
                let warn_at = 400 + WARN;
                if restart < warn_at {
                    assert_eq!(d.next_due(), Some(warn_at), "{which}");
                    assert_eq!(
                        case_of(dir.path()),
                        Some(Case::Active(Active::Turn)),
                        "{which}"
                    );
                    assert!(dispatches(&go(&mut d, warn_at)).is_empty(), "{which}");
                }
                assert_eq!(warnings(dir.path()).len(), 1, "{which}: warned once");
                assert_eq!(d.next_due(), Some(warn_at + NUDGE), "{which}");
                assert!(
                    dispatches(&go(&mut d, warn_at + NUDGE - 1)).is_empty(),
                    "{which}"
                );
                assert_eq!(dispatches(&go(&mut d, warn_at + NUDGE)).len(), 1, "{which}");
            }
        }
    }

    /// With the stall's nudge off the turn clank started is warned of and
    /// held for that named reason; with the stall watch off it is held for
    /// that one. Neither is left recovering with nothing due.
    #[test]
    fn a_silent_turn_clank_started_rests_only_on_a_named_reason() {
        let (dir, _record, mut d, f, _) = attempt_turn_open(FAILED, 400);
        let warn_only = Facts {
            stall: Some(Stall {
                warn: WARN,
                nudge: None,
            }),
            ..f.clone()
        };
        d.reconcile(vec![warn_only], 401);
        assert!(dispatches(&go(&mut d, 400 + WARN)).is_empty());
        assert_eq!(warnings(dir.path()).len(), 1);
        assert_eq!(
            case_of(dir.path()),
            Some(Case::HandsOff(HandsOff::StallNudgeOff))
        );
        assert_eq!(d.next_due(), None);

        let (dir, _record, mut d, f, _) = attempt_turn_open(FAILED, 400);
        d.reconcile(vec![Facts { stall: None, ..f }], 401);
        assert_eq!(
            case_of(dir.path()),
            Some(Case::HandsOff(HandsOff::StallWarnOff))
        );
        assert_eq!(d.next_due(), None);
    }

    /// An open turn whose silence cannot be timed is a record that cannot
    /// be read for the purpose: it goes the blind nudge's way, or is held
    /// because that policy is off. It is never left without either.
    #[test]
    fn a_silence_that_cannot_be_timed_goes_the_unreadable_records_way() {
        let running = snap([started("t1")]);
        let untimed = Ctx {
            stall: Some(ON),
            period: Some("stall-1-10".into()),
            quiet_since: None,
            ..owing(0, HELPER, None)
        };
        assert_eq!(
            standing(&running, &untimed),
            Some(Standing::HandsOff(HandsOff::BlindNudgeOff))
        );
        let blind = Fallback {
            identity: "w1".into(),
            every: 600,
        };
        let with_blind = Ctx {
            fallback: Some(blind.clone()),
            ..untimed.clone()
        };
        assert_eq!(
            standing(&running, &with_blind),
            Some(Standing::Recover(Trigger::Fallback(blind)))
        );
        let timed = Ctx {
            quiet_since: Some(5),
            ..untimed
        };
        assert!(matches!(
            standing(&running, &timed),
            Some(Standing::Recover(Trigger::Stall { since: 5, .. }))
        ));
    }

    /// A decision that cannot be recorded leaves the agent recovering, not
    /// forgotten: it is reported by the one deadline its failure set, and
    /// is made once the agent's state moves.
    #[test]
    fn a_recovery_that_cannot_be_recorded_is_still_due() {
        enable(Tool::Codex, Some(Transport::Typed));
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.jsonl");
        append(&record, &[&line(STARTED, "t1"), &line(DONE, "t1")]);
        write_issued(dir.path(), "corrupt");
        let f = codex_facts(dir.path(), &record, "session-one", true, false);
        let mut d = driver();
        d.reconcile(vec![f.clone()], 1);
        assert_eq!(load(dir.path()), None, "nothing could be recorded");
        assert_eq!(case_of(dir.path()), Some(Case::Recovering));
        assert_eq!(d.next_due(), Some(1 + REPORT_WITHIN), "its report is due");
        go(&mut d, 1 + REPORT_WITHIN);
        assert!(
            matches!(
                case_of(dir.path()),
                Some(Case::HandsOff(HandsOff::WaitingForYou(why))) if why.contains("could not be recorded")
            ),
            "{:?}",
            case_of(dir.path())
        );
        assert_eq!(d.next_due(), None, "reported, it waits on its cause alone");
        write_issued(dir.path(), 0);
        d.reconcile(vec![f], 2 + REPORT_WITHIN);
        assert_eq!(load(dir.path()).map(|e| e.kind), Some(Kind::Idle));
    }

    /// A record replaced, or cut short, is another quiet period.
    #[test]
    fn a_replaced_or_truncated_record_starts_a_new_period() {
        for how in ["replaced", "truncated"] {
            let (dir, record, mut d, _) = stalling(ON);
            go(&mut d, WARN);
            let body = format!("{}\n", line(STARTED, "t1"));
            match how {
                "replaced" => {
                    let fresh = dir.path().join("fresh.jsonl");
                    std::fs::write(&fresh, format!("{body}{}\n", line(ITEM, "t1"))).unwrap();
                    std::fs::rename(&fresh, &record).unwrap();
                }
                _ => std::fs::write(&record, &body).unwrap(),
            }
            written_at(&record, WARN + 10);
            touched(&mut d, &record, WARN + 10);
            assert!(dispatches(&go(&mut d, WARN + NUDGE)).is_empty(), "{how}");
            assert_eq!(d.next_due(), Some(WARN + 10 + WARN), "{how}");
        }
    }

    /// A turn that is over with work owed is to be recovered as idle,
    /// reachable or not. Only with no waiter connected and no way to
    /// resume its harness does clank keep its hands off, saying so: an
    /// agent it can neither hand work to nor start is not typed at.
    #[test]
    fn an_agent_with_no_waiter_that_clank_cannot_resume_is_held_not_recovered() {
        use crate::cli::agent_state::HandsOff;
        let owing = |no_waiter, transport| Ctx {
            obligated: true,
            no_waiter,
            ..ctx(100, transport, None)
        };
        let idle = |turn: &str| {
            Some(Standing::Recover(Trigger::Idle {
                turn: turn.to_string(),
            }))
        };
        let held = Some(Standing::HandsOff(HandsOff::CannotResume(
            crate::cli::resume::NO_CANDIDATE.into(),
        )));
        let over = snap([started("t1"), ended("t1", Outcome::Completed)]);
        let at_prompt = Snapshot::default();
        for (snapshot, turn) in [(&over, "t1"), (&at_prompt, AT_PROMPT)] {
            assert_eq!(standing(snapshot, &owing(true, HELPER)), idle(turn));
            assert_eq!(standing(snapshot, &owing(false, HELPER)), idle(turn));
            assert_eq!(
                standing(snapshot, &owing(false, None)),
                idle(turn),
                "a waiter may yet take it: {turn}"
            );
            assert_eq!(standing(snapshot, &owing(true, None)), held, "{turn}");
        }
        let (ep, effects) = decide(None, &over, &owing(true, None));
        assert_eq!(ep, None, "nothing is opened under the hold");
        assert!(effects.is_empty());
        assert_eq!(
            standing(
                &over,
                &Ctx {
                    obligated: false,
                    ..owing(true, None)
                }
            ),
            None,
            "owed nothing, there is nothing to hold"
        );
    }

    /// A Stop makes the latest turn read as over only while the record
    /// leaves it running, and never by rewriting what the record said: the
    /// record's own word for a turn stands, anything it says next ends
    /// what the Stop said with nothing to undo, and every way of reading a
    /// turn gives the same answer.
    #[test]
    fn a_reported_stop_ends_only_a_turn_the_record_leaves_running() {
        let mut open = snap([
            started("t0"),
            ended("t0", Outcome::Completed),
            started("t1"),
        ]);
        let recorded = open.turns.clone();
        open.set_stop(Some(Stop::Reported));
        assert_eq!(open.turns, recorded, "the record's word is not rewritten");
        assert_eq!(open.latest().unwrap().outcome, Outcome::Completed);
        assert_eq!(open.find("t1").unwrap().outcome, Outcome::Completed);
        assert_eq!(
            open.after("t0")
                .iter()
                .map(|t| &t.outcome)
                .collect::<Vec<_>>(),
            [&Outcome::Completed]
        );
        open.set_stop(Some(Stop::Unplaced));
        assert_eq!(open.stop(), Some(Stop::Unplaced));
        assert_eq!(open.latest().unwrap().outcome, Outcome::Running);
        open.set_stop(None);
        assert_eq!(open.latest().unwrap().outcome, Outcome::Running);

        open.set_stop(Some(Stop::Reported));
        open.apply(started("t2"));
        assert_eq!(open.stop(), None, "a newer turn: with no reset");
        assert_eq!(open.latest().unwrap().outcome, Outcome::Running, "t2 runs");
        assert_eq!(
            open.find("t1").unwrap().outcome,
            Outcome::Running,
            "and what the Stop said of t1 was never the record's word"
        );

        for own in [Outcome::Interrupted, Outcome::Failed("overloaded".into())] {
            let mut said = snap([started("t1")]);
            said.set_stop(Some(Stop::Reported));
            said.apply(ended("t1", own.clone()));
            assert_eq!(said.stop(), None, "{own:?}");
            assert_eq!(said.latest().unwrap().outcome, own);
            said.set_stop(Some(Stop::Reported));
            assert_eq!(said.stop(), None, "{own:?}: an ended turn takes no Stop");
            assert_eq!(said.latest().unwrap().outcome, own);
        }
        let mut retrying = snap([started("t1")]);
        retrying.set_stop(Some(Stop::Reported));
        retrying.apply(Fact::NativeRetry);
        assert_eq!(retrying.stop(), None, "the harness is retrying it");
        assert_eq!(retrying.latest().unwrap().outcome, Outcome::Running);
    }

    /// A look the gate holds spends the look it was owed and leaves nothing
    /// scheduled: folds that move nothing of the agent ask nothing again,
    /// and one that moves something, here a hold coming and going, owes
    /// one look, which sends once the gate lets it.
    #[test]
    fn a_held_look_sleeps_through_unchanged_folds_and_wakes_on_a_move() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        refold(&mut d, dir.path(), &rollout, 0);
        let mut asked = 0;
        let acts = d.due(60, |_, _| {
            asked += 1;
            Gate::Hold
        });
        assert!(dispatches(&acts).is_empty(), "{acts:?}");
        assert_eq!((asked, d.next_due()), (1, None));
        for now in 61..70 {
            assert!(refold(&mut d, dir.path(), &rollout, now).is_empty());
            assert_eq!(d.next_due(), None, "an unchanged fold at {now}");
        }
        let mut attended = codex_facts(dir.path(), &rollout, "session-one", true, false);
        attended.attended = true;
        d.reconcile(vec![attended], 70);
        assert_eq!(d.next_due(), None, "held by the fold");
        refold(&mut d, dir.path(), &rollout, 71);
        assert_eq!(d.next_due(), Some(0), "the hold's end owes a look");
        assert_eq!(dispatches(&go(&mut d, 71)).len(), 1);
        assert_eq!(d.next_due(), Some(71 + ANSWER_WITHIN));
    }

    /// What moves the agent between the look the gate held and the loop's
    /// next wait still reaches the episode: a projection, the news of its
    /// turns' custody that the live gate holds on, owes a look even
    /// unchanged; after that look holds again, an unchanged fold asks
    /// nothing, and a changed projection asks again.
    #[test]
    fn a_move_after_a_held_look_is_not_lost() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        refold(&mut d, dir.path(), &rollout, 0);
        assert!(d.due(60, |_, _| Gate::Hold).is_empty());
        assert_eq!(d.next_due(), None);
        d.project(&label(), Projection::default(), 61);
        assert_eq!(d.next_due(), Some(0), "custody moved under the held gate");
        assert!(d.due(61, |_, _| Gate::Hold).is_empty());
        refold(&mut d, dir.path(), &rollout, 62);
        assert_eq!(d.next_due(), None, "a fold that moved nothing");
        let asking = Projection {
            asking: Some("which plan?".into()),
            ..Projection::default()
        };
        d.project(&label(), asking, 63);
        assert_eq!(d.next_due(), Some(0), "a changed projection");
        assert_eq!(dispatches(&go(&mut d, 63)).len(), 1);
    }

    /// A claim a stale build cannot store waits on the installation: folds
    /// and record changes try nothing and leave its report where its first
    /// failure set it, as does the claim an install wake tries again while
    /// this build is still replaced. With this build back, the next install
    /// wake's claim is stored and sent once.
    #[test]
    fn a_stale_claim_waits_for_the_installation_to_move() {
        use crate::upgrade::tests::{AsProcess, Installed};
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let installed = Installed::current();
        let authority = installed.authority();
        let _as = AsProcess::of(&authority);
        let mut d = driver();
        refold(&mut d, dir.path(), &rollout, 0);
        installed.replace(1);
        let acts = d.due(60, |_, _| Gate::Go);

        assert!(acts.is_empty(), "{acts:?}");
        let held = |d: &Driver| {
            let w = d.agents.get(&label()).unwrap();
            w.failing
                .as_ref()
                .filter(|f| f.held())
                .map(|f| (f.report_by, f.cause == Some(Cause::Stale { heard: false })))
        };
        assert_eq!(held(&d), Some((60 + REPORT_WITHIN, true)));
        assert!(refold(&mut d, dir.path(), &rollout, 61).is_empty());
        assert!(touched(&mut d, &rollout, 62).is_empty());
        assert!(d.installed(63).is_empty());
        assert!(go(&mut d, 63).is_empty(), "still replaced");
        assert_eq!(held(&d), Some((60 + REPORT_WITHIN, true)));
        assert_eq!(d.next_due(), Some(60 + REPORT_WITHIN), "only its report");

        installed.install(crate::build_stamp::running());
        assert!(refold(&mut d, dir.path(), &rollout, 64).is_empty());
        assert!(held(&d).is_some(), "a fold is not the installation moving");
        assert!(d.installed(65).is_empty());
        assert_eq!(held(&d), None, "tried again");
        assert_eq!(dispatches(&go(&mut d, 65)).len(), 1);
        assert!(dispatches(&go(&mut d, 66)).is_empty());
    }

    /// A state file that will not take a claim is tried again through the
    /// repo watcher's own routing: its repair rings the fold that finds it
    /// moved, while a failed write's staging, which rings a fold too, tries
    /// nothing. Neither that activity nor its folds move the report, made
    /// at the deadline the first failure set, after which no clock wakes.
    #[test]
    fn a_repaired_state_file_is_heard_and_tries_the_held_claim() {
        use crate::cli::agent_state::{Case, HandsOff};
        use crate::fs_notice::tests::event;
        enable(Tool::Codex, Some(Transport::CodexStart));
        let root = tempfile::tempdir().unwrap();
        let clank = root.path().join(".clank");
        let agent = clank.join("agents").join(label().as_str());
        std::fs::create_dir_all(&agent).unwrap();
        let rollout = agent.join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let mut d = driver();
        refold(&mut d, &agent, &rollout, 0);
        let (tx, rang) = std::sync::mpsc::channel();
        let mut handle = crate::repo_watch::handler(
            tx.into(),
            clank.clone(),
            root.path().join(".git"),
            root.path().join(".git"),
            None,
            None,
            crate::fs_notice::Fault::default(),
        );
        let changed = |path: &Path| {
            event(
                notify::EventKind::Modify(notify::event::ModifyKind::Any),
                path,
            )
        };
        let heard = |d: &mut Driver, now: u64| {
            let rung = rang.try_recv().is_ok();
            while rang.try_recv().is_ok() {}
            if rung {
                refold(d, &agent, &rollout, now);
            }
            rung
        };
        let staging = agent.join(".state-x.json.tmp");
        let reported = |agent: &Path| {
            matches!(
                case_of(agent),
                Some(Case::HandsOff(HandsOff::WaitingForYou(why))) if why.contains("could not be recorded")
            )
        };

        let blocked = block_storage(&agent);
        assert!(go(&mut d, 60).is_empty());
        let report_by = 60 + REPORT_WITHIN;
        for now in (61..report_by).step_by(30) {
            handle(changed(&staging));
            assert!(heard(&mut d, now), "staging rings a fold");
            assert!(go(&mut d, now).is_empty(), "which tries nothing");
            assert_eq!(d.next_due(), Some(report_by), "nor moves the report");
        }
        // Status can be written again; the claim's state has not moved.
        drop(blocked);
        assert!(refold(&mut d, &agent, &rollout, report_by - 1).is_empty());
        assert!(
            d.agents
                .get(&label())
                .unwrap()
                .failing
                .as_ref()
                .is_some_and(|f| f.held()),
            "a fold that finds the file unmoved tries nothing"
        );
        assert!(!reported(&agent));
        go(&mut d, report_by);
        assert!(reported(&agent), "{:?}", case_of(&agent));
        assert_eq!(d.next_due(), None, "reported, nothing wakes on a clock");

        moved(&agent);
        handle(changed(&crate::agent_store::state::path(&agent)));
        assert!(heard(&mut d, report_by + 1), "the repair rings a fold");
        assert_eq!(d.next_due(), Some(60), "the claim's deadline is due again");
        assert_eq!(dispatches(&go(&mut d, report_by + 1)).len(), 1);
    }

    /// A look a held log kept the gate from is owed again by that lock's
    /// release, through the driver's release path, though the fold after it
    /// finds nothing else moved: exactly one look, which sends. A fold that
    /// is not a release, or a release after a look custody held, asks
    /// nothing.
    #[test]
    fn a_released_lock_owes_the_look_it_held_and_nothing_else_does() {
        enable(Tool::Codex, Some(Transport::CodexStart));
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        append(&rollout, &[&line(STARTED, "t1"), &line(FAILED, "t1")]);
        let facts = || {
            vec![codex_facts(
                dir.path(),
                &rollout,
                "session-one",
                true,
                false,
            )]
        };
        let mut d = driver();
        d.reconcile(facts(), 0);
        assert!(d.due(60, |_, _| Gate::Hold).is_empty());
        d.released(facts(), 61);
        assert_eq!(d.next_due(), None, "custody held it, not a lock");

        d.project(&label(), Projection::default(), 62);
        assert!(d.due(62, |_, _| Gate::Contended).is_empty());
        assert_eq!(d.next_due(), None);
        d.reconcile(facts(), 63);
        assert_eq!(d.next_due(), None, "a fold that is no release");
        d.released(facts(), 64);
        assert_eq!(d.next_due(), Some(0), "the release owes the held look");
        let mut asked = 0;
        let acts = d.due(64, |_, _| {
            asked += 1;
            Gate::Go
        });
        assert_eq!((asked, dispatches(&acts).len()), (1, 1));
        d.released(facts(), 65);
        assert_eq!(d.next_due(), Some(64 + ANSWER_WITHIN), "spent");
    }

    /// A repair that lands between a failed read or write of the agent's
    /// state and the hold it installs, with nothing written after it, is a
    /// move: the fold its write rings retries, and the attempt is sent.
    #[test]
    fn a_repair_between_a_failure_and_its_hold_is_not_lost() {
        for broken in ["issued number", "episode storage"] {
            enable(Tool::Codex, Some(Transport::Typed));
            let (dir, record, mut d) = idle_codex();
            let agent = dir.path().to_path_buf();
            match broken {
                "issued number" => {
                    write_issued(&agent, "corrupt");
                    on_failure(move || write_issued(&agent, 0));
                }
                _ => {
                    let blocked = block_storage(&agent);
                    on_failure(move || unblock_storage(blocked, &agent));
                }
            }
            assert!(go(&mut d, IDLE_WAITS[0]).is_empty(), "{broken}");
            assert!(
                d.agents
                    .get(&label())
                    .unwrap()
                    .failing
                    .as_ref()
                    .is_some_and(|f| f.held()),
                "{broken}: held"
            );
            refold(&mut d, dir.path(), &record, IDLE_WAITS[0] + 1);
            assert_eq!(
                dispatches(&go(&mut d, IDLE_WAITS[0] + 1)).len(),
                1,
                "{broken}: retried"
            );
        }
    }

    /// agy's transcript recorded as `file`, its first `steps` lines.
    fn agy_steps(file: &str, steps: usize) -> Vec<String> {
        std::fs::read_to_string(format!(
            "{}/../core/tests/fixtures/agy/{file}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
        .lines()
        .take(steps)
        .map(str::to_string)
        .collect()
    }

    /// Recorded while Esc cancelled a running command, then the model.
    const AGY_ESC_MID_TURN: &str = "transcript_esc_mid_turn.jsonl";
    /// Recorded while Esc killed a parked Stop hook, then with a Stop
    /// hook's continuation.
    const AGY_ESC_PARKED: &str = "transcript_esc_parked_stop.jsonl";

    /// Recorded around agy's own background tasks: a `clank wait` and a
    /// `clank run` left running, their exits waking the model, and Esc.
    const AGY_BACKGROUND_WAKE: &str = "transcript_background_wake.jsonl";
    /// Recorded with a SessionStart system message, and a wait that failed
    /// inside agy's sandbox.
    const AGY_SANDBOXED_WAIT: &str = "transcript_session_start_sandboxed_wait.jsonl";

    fn agy_read(file: &str, steps: usize) -> Snapshot {
        let mut reader = RecordReader::new(Tool::Agy, "c");
        let mut snap = Snapshot::default();
        for line in agy_steps(file, steps) {
            if let Some(fact) = reader.read(&line) {
                snap.apply(fact);
            }
        }
        snap
    }

    fn latest_of(snap: &Snapshot) -> (&str, &Outcome) {
        let t = snap.latest().unwrap();
        (t.id.as_str(), &t.outcome)
    }

    /// A background task agy runs, the agent's own `clank wait` included,
    /// opens no turn: its step stays RUNNING in the record long after the
    /// turn that started it ended. The SYSTEM_MESSAGE agy writes when such a
    /// task exits while the model is idle starts a turn, and one written
    /// within a turn is part of it. A task message held across a turn Esc
    /// cancelled starts the turn the person's next line joins.
    #[test]
    fn agys_background_tasks_open_no_turn_and_their_wakes_start_one() {
        let armed = agy_read(AGY_BACKGROUND_WAKE, 4);
        assert_eq!(latest_of(&armed), ("0", &Outcome::Completed));
        assert_eq!(
            latest_of(&agy_read(AGY_BACKGROUND_WAKE, 7)),
            ("4", &Outcome::Interrupted)
        );
        assert_eq!(
            latest_of(&agy_read(AGY_BACKGROUND_WAKE, 14)),
            ("10", &Outcome::Completed),
            "a daemon wait left running is no turn"
        );
        assert_eq!(
            latest_of(&agy_read(AGY_BACKGROUND_WAKE, 15)),
            ("14", &Outcome::Running),
            "the wait's exit woke the model"
        );
        assert_eq!(
            latest_of(&agy_read(AGY_BACKGROUND_WAKE, 18)),
            ("14", &Outcome::Completed),
            "the next wait it armed is no turn"
        );
        let whole = agy_read(AGY_BACKGROUND_WAKE, usize::MAX);
        assert_eq!(
            whole.ids().collect::<Vec<_>>(),
            ["0", "4", "7", "8", "10", "14", "18", "22"]
        );
        assert_eq!(latest_of(&whole), ("22", &Outcome::Completed));
        assert!(
            whole
                .latest()
                .unwrap()
                .text
                .as_deref()
                .is_some_and(|t| t.contains("finished with result"))
        );

        let sandboxed = agy_read(AGY_SANDBOXED_WAIT, usize::MAX);
        assert_eq!(
            sandboxed.ids().collect::<Vec<_>>(),
            ["0", "5"],
            "a SessionStart's system message is the first turn's"
        );
        assert_eq!(latest_of(&sandboxed), ("5", &Outcome::Completed));
    }

    /// agy's record as it stood at each recorded moment: a turn the model
    /// answered is over, a step Esc cancelled ends its turn interrupted,
    /// a turn Esc cancelled while the model generated stays open, nothing
    /// is recorded when Esc kills a parked Stop hook, and a Stop hook's
    /// continuation is a turn of its own.
    #[test]
    fn agys_recorded_turns_read_as_they_ended() {
        let first = agy_read(AGY_ESC_MID_TURN, 2);
        assert_eq!(latest_of(&first), ("0", &Outcome::Completed));
        assert_eq!(
            first.latest().unwrap().text.as_deref(),
            Some("reply with just: ok")
        );
        for steps in [4, 5] {
            assert_eq!(
                latest_of(&agy_read(AGY_ESC_MID_TURN, steps)),
                ("2", &Outcome::Running),
                "a tool call and its result end no turn"
            );
        }
        assert_eq!(
            latest_of(&agy_read(AGY_ESC_MID_TURN, 6)),
            ("2", &Outcome::Completed)
        );
        assert_eq!(
            latest_of(&agy_read(AGY_ESC_MID_TURN, 8)),
            ("6", &Outcome::Running)
        );
        assert_eq!(
            latest_of(&agy_read(AGY_ESC_MID_TURN, 9)),
            ("6", &Outcome::Interrupted)
        );
        let whole = agy_read(AGY_ESC_MID_TURN, usize::MAX);
        assert_eq!(latest_of(&whole), ("9", &Outcome::Running));
        assert_eq!(whole.ids().collect::<Vec<_>>(), ["0", "2", "6", "9"]);

        assert_eq!(
            latest_of(&agy_read(AGY_ESC_PARKED, 2)),
            ("0", &Outcome::Completed)
        );
        let continued = agy_read(AGY_ESC_PARKED, usize::MAX);
        assert_eq!(
            continued.ids().collect::<Vec<_>>(),
            ["0", "2", "3", "5", "7"]
        );
        assert_eq!(latest_of(&continued), ("7", &Outcome::Completed));
        assert!(
            continued
                .latest()
                .unwrap()
                .text
                .as_deref()
                .is_some_and(|t| t.contains("Stop hook blocked termination: clank wake"))
        );
    }

    /// Synthetic, from the recorded turn that ran a command: a system
    /// message that arrives while a turn runs is part of it.
    #[test]
    fn an_agy_system_message_mid_turn_starts_nothing() {
        let mut lines = agy_steps(AGY_ESC_MID_TURN, 4);
        lines.push(
            r#"{"step_index":4,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"x"}"#
                .into(),
        );
        let mut reader = RecordReader::new(Tool::Agy, "c");
        let facts: Vec<Fact> = lines.iter().filter_map(|l| reader.read(l)).collect();
        assert_eq!(
            facts.last(),
            Some(&Fact::Started {
                id: "2".into(),
                text: Some(
                    "run the shell command 'sleep 3 && echo done' in the foreground, then reply \
                     with just: finished"
                        .into()
                ),
            })
        );
    }

    /// An agy agent bound to its recorded transcript's first `steps`
    /// lines, owed work, with no waiter connected since `0`, and the turn
    /// projection `projected` gives of that record, looked at `now`.
    fn agy_agent(
        dir: &Path,
        file: &str,
        steps: usize,
        projected: impl FnOnce(&Path) -> Projection,
        now: u64,
    ) -> (Driver, PathBuf) {
        let record = dir.join("transcript_full.jsonl");
        let lines = agy_steps(file, steps);
        append(
            &record,
            &lines.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let projection = projected(&record);
        let mut d = driver();
        d.reach(
            Waiters {
                connected: Default::default(),
                settled: true,
            },
            0,
        );
        let f = Facts {
            projection,
            ..facts("agy", dir, &record, "session-one", true, false)
        };
        d.reconcile(vec![f], now);
        (d, record)
    }

    fn agy_status(dir: &Path, now: u64) -> (crate::cli::agent_state::Activity, String) {
        let state = crate::cli::agent_state::load(dir).unwrap();
        let line = crate::cli::agent_state::line(&state, now);
        (state.activity, line)
    }

    /// Esc on a running command: agy writes the step cancelled, and the
    /// agent reads INTERRUPTED, held for a person.
    #[test]
    fn an_agy_turn_esc_cancelled_mid_turn_is_interrupted() {
        use crate::cli::agent_state::{Activity, Case, HandsOff};
        let dir = tempfile::tempdir().unwrap();
        agy_agent(
            dir.path(),
            AGY_ESC_MID_TURN,
            9,
            |_| Projection::default(),
            100,
        );
        let (activity, line) = agy_status(dir.path(), 100);
        assert_eq!(activity, Activity::Interrupted);
        assert!(
            line.starts_with(crate::cli::agent_state::INTERRUPTED),
            "{line}"
        );
        assert_eq!(
            case_of(dir.path()),
            Some(Case::HandsOff(HandsOff::Interrupted))
        );
    }

    /// A cancellation the record has moved past is not the agent's state:
    /// the next turn, recorded after it, is.
    #[test]
    fn an_old_agy_cancellation_is_not_read_as_current() {
        use crate::cli::agent_state::Activity;
        let dir = tempfile::tempdir().unwrap();
        agy_agent(
            dir.path(),
            AGY_ESC_MID_TURN,
            usize::MAX,
            |_| Projection::default(),
            100,
        );
        let (activity, line) = agy_status(dir.path(), 100);
        assert!(
            matches!(activity, Activity::Working(_) | Activity::TurnOpen),
            "{activity:?}"
        );
        assert!(
            !line.contains(crate::cli::agent_state::INTERRUPTED),
            "{line}"
        );
    }

    /// Esc on a parked Stop hook writes nothing: the turn the model ended
    /// is the agent's last, so with no waiter it is unreachable, never
    /// unknown.
    #[test]
    fn an_agy_parked_stop_esc_reads_its_completed_turn() {
        use crate::cli::agent_state::Activity;
        let dir = tempfile::tempdir().unwrap();
        let now = crate::cli::agent_state::UNREACHABLE_AFTER + 100;
        agy_agent(
            dir.path(),
            AGY_ESC_PARKED,
            2,
            |_| Projection::default(),
            now,
        );
        let (activity, line) = agy_status(dir.path(), now);
        assert_eq!(activity, Activity::Idle);
        assert!(
            line.starts_with(crate::cli::agent_state::UNREACHABLE),
            "{line}"
        );
    }

    /// The Stop agy's hook reported past its continuation cap, placed in
    /// `record` as the hook places it.
    fn capped_at(record: &Path) -> Projection {
        let place = crate::cli::wake_repeat::place(Tool::Agy, Some(record), None);
        Projection {
            stopped: Some(clank_core::turn_policy::Stopped {
                turn: place.turn,
                position: place.position,
                read_to: place.read_to,
                at: 0,
                hook_started: None,
                listed: None,
                capped: true,
            }),
            ..Default::default()
        }
    }

    /// An agent whose last turn ended at agy's continuation cap waits for a
    /// person, and says why; once its record moves past that turn the cap
    /// says nothing, and the agent is recovered like any other. The
    /// recorded continuation after it stands in for the person's next
    /// message, which is a newer turn too.
    #[test]
    fn an_agy_agent_past_the_continuation_cap_waits_for_you() {
        use crate::cli::agent_state::{Case, HandsOff};
        let dir = tempfile::tempdir().unwrap();
        let now = crate::cli::agent_state::UNREACHABLE_AFTER + 100;
        let (mut d, record) = agy_agent(dir.path(), AGY_ESC_PARKED, 7, capped_at, now);
        assert_eq!(
            d.agents[&label()]
                .projection
                .stopped
                .as_ref()
                .unwrap()
                .turn
                .as_deref(),
            Some("5")
        );
        assert_eq!(
            case_of(dir.path()),
            Some(Case::HandsOff(HandsOff::WaitingForYou(
                CONTINUATION_CAP.into()
            )))
        );
        let (_, line) = agy_status(dir.path(), now);
        assert!(
            line.contains(&format!("waiting for you · {CONTINUATION_CAP}")),
            "{line}"
        );

        append(
            &record,
            &agy_steps(AGY_ESC_PARKED, 9)[7..]
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        );
        touched(&mut d, &record, now + 1);
        assert_eq!(case_of(dir.path()), Some(Case::Recovering));
    }

    /// A Stop that was not capped holds nothing for a person: the agent is
    /// recovered.
    #[test]
    fn an_uncapped_agy_stop_is_not_the_cap() {
        use crate::cli::agent_state::Case;
        let dir = tempfile::tempdir().unwrap();
        let uncapped = |record: &Path| {
            let mut stop = capped_at(record);
            stop.stopped.as_mut().unwrap().capped = false;
            stop
        };
        agy_agent(dir.path(), AGY_ESC_PARKED, 7, uncapped, 100);
        assert_eq!(case_of(dir.path()), Some(Case::Recovering));
    }
}
