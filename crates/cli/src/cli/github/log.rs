//! The per-agent github event WAL (github-offline-catchup): an
//! append-only JSONL inbox with an explicit handled/unhandled
//! lifecycle. Every ingested github event is appended here BEFORE it
//! is presented, so a crash between
//! append and emit re-presents the event on the next arm
//! (at-least-once, never silent loss).
//!
//! Invariants the format encodes:
//! - **One atomic primary record per observed feed event** (codex
//!   df3f1a7): a PRESENTABLE event appends exactly one `inbox` record
//!   (carrying its feed id); a non-presentable observation (filtered
//!   kind, own action, unclassifiable, action-key-deduped, baseline)
//!   appends exactly one `obs` record. The durable cursor rebuilds
//!   from the identities of BOTH forms, so a single append is always
//!   the complete durable decision for its event — no prefix of the
//!   log can mark an event seen without also holding its presentable
//!   payload.
//! - **Independent identity horizons** (codex 82a221a): poll events
//!   carry a `feed_id`; rows from the webhook relay older clanks ran
//!   carry only a content-derived `action_key`. Either may be
//!   absent; records persist whichever identities exist so both the
//!   feed-id cursor and the coordinator's action-key horizon rebuild
//!   from the log alone.
//! - **All writers share one sidecar-lock protocol** (codex 899f915):
//!   ingest appends hold the sidecar lock SHARED and open the log AFTER
//!   acquiring it. User acknowledgements and reply transactions hold it
//!   EXCLUSIVE for their read/check/append; compaction holds it EXCLUSIVE
//!   and replaces the file by rename. Locking a sidecar —
//!   never the log inode itself — means an appender can't write
//!   through a stale fd into a file the compactor just replaced.
//! - **The monitor's loop never waits for a sidecar** (I9): an agent or
//!   CLI process can hold one for as long as it likes. Each event-log
//!   operation the loop runs takes its lock once, first, without waiting
//!   ([`Locking::Try`]), and hands that [`Sidecar`] to every step, so no
//!   step acquires again. A held lock leaves the source unavailable for
//!   the pass: its items absent, which is neither empty nor handled, and
//!   loop waiting for its release ([`when_released`]). Processes off the
//!   loop wait.
//! - **Failure domains are separate** (codex 899f915): `state.json`
//!   is cache metadata (ETag / poll-interval floor); corruption there
//!   resets only the cache. Only the WAL itself corrupting degrades
//!   to a fresh baseline — and a torn FINAL line (no trailing
//!   newline) is a normal crash artifact, dropped alone, while an
//!   unparseable interior line quarantines the whole file to
//!   `<name>.corrupt`.

use std::io::Write;
use std::path::{Path, PathBuf};

use clank_core::wait::WaitItem;

mod interruption;
mod message;
mod presentation;
mod timer;
pub(crate) use interruption::{Interrupt, InterruptAttempt, InterruptOutcome};
pub(crate) use message::{
    Acceptance, MessageReceipt, ReplyOperation, ReplyOperationState, ReplyRoute,
};
pub(crate) use timer::recurring_progress;

#[allow(
    clippy::large_enum_variant,
    reason = "one per accepted timer fire, moved straight into the wait queue"
)]
#[derive(Debug)]
pub(crate) enum RecurringTransition {
    Future(u64),
    Pending,
    Accepted { seq: u64, item: WaitItem },
}

/// Newest identities kept for dedup horizons. The github `/events`
/// feed retains only ~300 events, so identities beyond this are dead
/// weight for reconciliation.
pub(crate) const LOG_IDENTITY_CAP: usize = 1000;

/// Total-line threshold that triggers compaction on ingest appends.
pub(crate) const COMPACT_AT: usize = 4 * LOG_IDENTITY_CAP;

/// Presentation retention (log-timeline-github-events): compaction
/// keeps this many of the NEWEST handled inbox records verbatim —
/// payload, identities, event time, and their ack records — so the
/// timeline surfaces don't lose the recent "event, then fix"
/// narrative to a threshold compaction. Older handled records fold to
/// identity observations as before.
pub(crate) const DISPLAY_CAP: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Transport {
    Timer,
    Poll,
    /// Written by the webhook relay of older clanks; still read.
    Relay,
    /// A line a command source's producer printed
    /// (a-command-is-an-event-source-like-any-other). It shares this
    /// log so it shares the lifecycle — `clank events list/show/ack`
    /// finds it by the same directory glob, and an unacked one is
    /// never compacted away.
    Command,
    /// A message one agent sent another
    /// (`a-message-is-an-event-like-any-other`). Its own transport
    /// rather than borrowing `Command`'s: nothing produced it by
    /// running, and a reader asking where a row came from deserves the
    /// answer "somebody sent it".
    Message,
}

impl Transport {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Transport::Timer => "timer",
            Transport::Poll => "poll",
            Transport::Relay => "relay",
            Transport::Command => "command",
            Transport::Message => "message",
        }
    }
}

/// Default envelope version. Record-specific semantic changes are admitted
/// explicitly by `Record::understood`; additive fields do not bump this.
const CURRENT_V: u64 = 1;
/// Older Message readers must not discard the reply obligation and plain-ack.
const REPLY_REQUIRED_MESSAGE_V: u64 = 2;

/// One immutable answer attempt. Routing is captured here too, so retries made
/// through another stored copy still answer using the original transaction.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct EventReply {
    pub(crate) id: String,
    pub(crate) text: String,
    pub(crate) author: String,
    pub(crate) idempotency_key: String,
    pub(crate) route: clank_core::wait::CommandReplyRoute,
}

/// One parsed log line: a record this version owns, or a FOREIGN one
/// (unknown `t`, future `v`, or a known `t` whose fields drifted) —
/// preserved byte-verbatim, skipped for semantics, but its envelope
/// `seq` still reserves allocator namespace (codex 7e6e585).
#[derive(Debug, Clone)]
enum Line {
    Known(Box<Record>),
    Foreign {
        raw: String,
        seq: Option<u64>,
    },
    /// An inbox row of a kind this build retired. It means nothing and is
    /// owed nothing, but keeps its `seq` reserved until compaction drops it
    /// with its acks, so a stale plain ack never covers a new event.
    Retired {
        seq: u64,
    },
}

/// Item kinds older clanks logged that this one no longer has. `run_ended`
/// repeated a `clank run`'s end, which the agent's harness already reports.
const RETIRED_KINDS: &[&str] = &["run_ended"];

fn retired_seq(value: &serde_json::Value) -> Option<u64> {
    let kind = value.get("item")?.get("kind")?.as_str()?;
    if value.get("t")?.as_str()? != "inbox" || !RETIRED_KINDS.contains(&kind) {
        return None;
    }
    value.get("seq")?.as_u64()
}

/// One JSONL line. `t`-tagged so a reader can never confuse its record
/// forms, whatever optional fields they share. `t`, `v`, and `seq`
/// are the VERSION-STABLE ENVELOPE: framing keys owned by every
/// version forever; all other keys are private to their `t`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Record {
    /// Some accepted reply bodies aged out while their parent remains retained.
    MessageHistoryPruned { v: u64, seq: u64, ident: String },
    /// First successful model delivery of an exact retained inbox copy.
    Presentation {
        v: u64,
        seq: u64,
        ident: String,
        at: u64,
    },
    /// A reply's immutable intent, then the same record with its acceptance.
    /// The tag predates command replies and stays, so old logs read.
    #[serde(rename = "message_operation")]
    ReplyOperation {
        v: u64,
        seq: u64,
        operation: ReplyOperation,
        receipt: Option<Acceptance>,
    },
    MessageReceipt {
        v: u64,
        seq: u64,
        receipt: MessageReceipt,
        released: bool,
    },
    /// Claim precedes the side effect; outcome never acknowledges the event.
    Interrupt {
        v: u64,
        seq: u64,
        ident: String,
        at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<InterruptOutcome>,
    },
    /// Compacted recurring acknowledgement evidence and allocator reservation.
    /// Never a selector or a separate completion transaction.
    TimerProgress {
        v: u64,
        seq: u64,
        generation: clank_core::agent_config::TimerGeneration,
        generation_id: String,
        #[serde(deserialize_with = "timer::deserialize_coverage")]
        covered_through: Option<u64>,
    },
    /// Primary record of a PRESENTABLE event: the complete wake
    /// payload, re-presented byte-faithfully as backlog.
    Inbox {
        v: u64,
        seq: u64,
        at: u64,
        /// The event's github-side time (epoch), when the payload
        /// carried one — additive optional field, v stays 1
        /// (log-timeline-github-events). Timeline surfaces fall back
        /// to `at` when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event_at: Option<u64>,
        /// BORN HANDLED (github-watch-resilience): a pre-watch event
        /// logged at baseline with its payload for the timeline —
        /// never backlog, never re-presented, no ack record needed.
        /// One atomic append per event, like every primary record.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        baseline: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
        /// The source's description for its interruption hint, as it was
        /// when the event was accepted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interrupt_hint: Option<String>,
        transport: Transport,
        #[serde(skip_serializing_if = "Option::is_none")]
        feed_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        action_key: Option<String>,
        item: WaitItem,
    },
    /// Primary record of a NON-presentable observation: identity only.
    Obs {
        v: u64,
        at: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        feed_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        action_key: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        baseline: bool,
    },
    /// Written by the webhook relay of older clanks when deliveries
    /// were evicted at intake; still read. A diagnostic: it carries no
    /// identity and decides nothing.
    RelayOverflow { v: u64, at: u64, dropped: u64 },
    /// Secondary: marks an inbox seq handled. A PLAIN ack (no
    /// `ident`) covers every row of its seq; a DISCRIMINATED ack
    /// covers exactly the rows whose logical identity equals `ident`
    /// (wal-single-ingest-writer: damaged logs can hold two DIFFERENT
    /// events at one seq). Additive field — v stays 1.
    Ack {
        v: u64,
        seq: u64,
        at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ident: Option<String>,
        /// Backend acceptance and local retirement are one record.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<EventReply>,
    },
    /// Persisted before calling the backend. It does not acknowledge the event.
    ReplyIntent {
        v: u64,
        seq: u64,
        ident: String,
        at: u64,
        reply: EventReply,
    },
}

impl Record {
    fn understood(&self) -> bool {
        if self.version() <= CURRENT_V {
            // Required-message semantics are never encoded as additive v1
            // fields: an older reader would silently discard the obligation.
            return !matches!(
                self,
                Record::Inbox {
                    item: WaitItem::Message {
                        requires_reply: true,
                        ..
                    },
                    ..
                }
            );
        }
        matches!(
            self,
            Record::Inbox {
                v: REPLY_REQUIRED_MESSAGE_V,
                transport: Transport::Message,
                item: WaitItem::Message {
                    requires_reply: true,
                    reply_route: Some(_),
                    ..
                },
                ..
            }
        )
    }
    fn version(&self) -> u64 {
        match self {
            Record::ReplyOperation { v, .. }
            | Record::MessageReceipt { v, .. }
            | Record::MessageHistoryPruned { v, .. } => *v,
            Record::Inbox { v, .. }
            | Record::Obs { v, .. }
            | Record::Ack { v, .. }
            | Record::TimerProgress { v, .. }
            | Record::ReplyIntent { v, .. } => *v,
            Record::Interrupt { v, .. } | Record::Presentation { v, .. } => *v,
            Record::RelayOverflow { v, .. } => *v,
        }
    }
}

/// The CANONICAL logical identity of an inbox row — one definition
/// shared by fold, read_rows, the events resolver, and compaction
/// (wal-single-ingest-writer; no consumer may reimplement this
/// seq-keyed). Action-key first: that is the coordinator's
/// cross-transport contract (a poll copy carries both identities, its
/// relay twin only the key). Identity-less rows hash their COMPLETE
/// logical content — rows identical across all of it form one
/// indistinguishable occurrence group by construction.
pub(crate) fn logical_ident(
    feed_id: Option<&str>,
    action_key: Option<&str>,
    event_at: Option<u64>,
    transport: Transport,
    item: &WaitItem,
) -> String {
    if let Some(k) = action_key {
        return format!("k:{k}");
    }
    if let Some(f) = feed_id {
        return format!("f:{f}");
    }
    // blake3 over the serialized complete content: the discriminator
    // is a CORRECTNESS selector over user-controlled content, so it
    // must be collision-resistant — a collision would silently merge
    // and jointly acknowledge distinct events (codex 20cdd09).
    let content = serde_json::to_string(&(item, event_at, transport)).unwrap_or_default();
    let hex = blake3::hash(content.as_bytes()).to_hex();
    format!("h:{}", &hex.as_str()[..32])
}

/// The one ack-selector matcher: does this ack cover a row?
fn ack_covers(ack_seq: u64, ack_ident: Option<&str>, row_seq: u64, row_ident: &str) -> bool {
    ack_seq == row_seq && ack_ident.is_none_or(|i| i == row_ident)
}

/// An optional answer becomes owed once submitted, even if its original event
/// allowed plain ack. Presentation must give the same policy as the writer.
fn mark_pending_reply(item: &mut WaitItem) {
    if let WaitItem::CommandEvent { requires_reply, .. }
    | WaitItem::Message { requires_reply, .. } = item
    {
        *requires_reply = true;
    }
}

/// Cache metadata sidecar — NEVER load-bearing for at-least-once.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct StateFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    poll_interval_floor: Option<u64>,
    /// Whether the FEED has completed a baseline.
    ///
    /// `None` means a file written before this field existed, which
    /// is why it is an option rather than a bool: defaulting a
    /// missing field to false told every already-installed agent that
    /// its feed had never baselined, and swallowed the events it
    /// missed while away (codex ae48e92). A reader that finds it
    /// absent falls back to the evidence the WAL itself carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    feed_baselined: Option<bool>,
    saved_at: u64,
}

/// An unhandled inbox entry, ready to re-present.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct InboxEntry {
    pub(crate) seq: u64,
    /// The row's canonical logical identity — takeover suppression is
    /// keyed on (seq, ident), never seq alone (codex 20cdd09).
    pub(crate) ident: String,
    pub(crate) item: WaitItem,
}

/// [`EventLog::read_rows`]'s result: the inbox rows plus how many
/// foreign records the read skipped, plus accepted outgoing custody independent
/// of whether the original inbox body remains in the display horizon.
#[derive(Debug)]
pub(crate) struct ReadRows {
    pub(crate) outgoing_replies: Vec<ReplyOperationState>,
    pub(crate) rows: Vec<EventRow>,
    pub(crate) foreign: usize,
}

/// One inbox entry with its lifecycle state — the `clank events`
/// inspector's row. Carries the record's durable identities
/// (feed id / action key): they're exactly the state one needs when
/// diagnosing poll/relay dedup or offline catch-up (codex c009500).
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct EventRow {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) replies: Vec<ReplyOperationState>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) reply_history_pruned: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) interrupt: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) interrupt_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) interrupt_attempt: Option<InterruptAttempt>,
    pub(crate) seq: u64,
    pub(crate) at: u64,
    /// Github-side event time when known; display time is
    /// `event_at.unwrap_or(at)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) event_at: Option<u64>,
    pub(crate) transport: Transport,
    pub(crate) acked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) woken_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reply: Option<EventReply>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) reply_accepted: bool,
    /// Pre-watch history logged at baseline (born handled).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) baseline: bool,
    /// The row's canonical logical identity ([`logical_ident`]) — the
    /// discriminator targeted acks use.
    pub(crate) ident: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) feed_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) action_key: Option<String>,
    pub(crate) item: WaitItem,
}

/// [`EventLog::fold`]'s output.
struct FoldOut {
    unhandled: Vec<InboxEntry>,
    feed_ids: Vec<String>,
    action_keys: Vec<String>,
    max_seq: u64,
    lines: usize,
    foreign: usize,
}

/// Everything a warm arm needs, rebuilt from the artifacts.
#[derive(Debug, Default)]
pub(crate) struct LoadedLog {
    /// Present iff the log file existed and parsed (a warm start —
    /// reconcile instead of baseline).
    pub(crate) warm: bool,
    /// Unhandled inbox entries in append (seq) order.
    pub(crate) unhandled: Vec<InboxEntry>,
    /// Newest-last feed ids from both primary forms, capped.
    pub(crate) feed_ids: Vec<String>,
    /// Newest-last action keys from both primary forms, capped.
    pub(crate) action_keys: Vec<String>,
    pub(crate) etag: Option<String>,
    pub(crate) poll_interval_floor: Option<u64>,
    /// Whether the feed baselined — see [`StateFile`]. `None` from a
    /// file that predates the field; the caller falls back to the
    /// WAL's own evidence.
    pub(crate) feed_baselined: Option<bool>,
    /// The WAL was quarantined (interior corruption) — caller warns
    /// once and baselines fresh.
    pub(crate) log_quarantined: bool,
    /// `state.json` was corrupt — caller warns once; ONLY the cache
    /// resets, the WAL contents above are still authoritative.
    pub(crate) state_corrupt: bool,
    /// Well-formed records from another clank version, preserved but
    /// skipped — caller warns once with the count.
    pub(crate) foreign: usize,
}

/// How an operation takes a log's sidecar lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Locking {
    /// Block until it is free: CLI commands and a wait client's producers.
    #[default]
    Wait,
    /// Take it at once or not at all: the monitor's serve loop (I9).
    Try,
}

/// What an operation under [`Locking::Try`] did: it ran, or another open
/// file held the sidecar and it did nothing at all.
#[must_use]
#[derive(Debug)]
pub(crate) enum Tried<T> {
    Ran(T),
    Contended,
}

/// Proof that this process holds a log's sidecar flock, shared or
/// exclusive, until dropped. Shared = append,
/// exclusive = ack, reply, compaction. A step of a larger operation takes
/// the operation's guard by reference, so it never acquires again.
pub(crate) struct Sidecar {
    _file: std::fs::File,
    path: PathBuf,
    exclusive: bool,
}

/// Sidecars and ingest leases a test has another process hold. A flock
/// taken in this test process is copied, still held, into any child a
/// parallel test spawns, until that child's exec (see `proc_run`), so its
/// release cannot be observed at a known moment and an assertion after it
/// would race.
#[cfg(test)]
mod elsewhere {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::{Condvar, Mutex};

    static HELD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    static RELEASED: Condvar = Condvar::new();

    pub(super) fn hold(paths: &[PathBuf]) {
        HELD.lock().unwrap().extend(paths.iter().cloned());
    }

    pub(super) fn release(paths: &[PathBuf]) {
        let mut held = HELD.lock().unwrap();
        for path in paths {
            held.remove(path);
        }
        RELEASED.notify_all();
    }

    /// Ingest leases held elsewhere that a [`super::Take::Patient`] take
    /// waited on.
    static WAITED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

    /// Whether this process may go on to take the lease at `path`, waiting
    /// on a holder elsewhere as `take` does.
    pub(super) fn admits_lease(path: &Path, take: super::Take) -> bool {
        let held = HELD.lock().unwrap();
        if !held.contains(path) {
            return true;
        }
        match take {
            super::Take::Now => false,
            super::Take::Patient => {
                WAITED.lock().unwrap().insert(path.to_path_buf());
                let (held, _) = RELEASED
                    .wait_timeout_while(held, clank_user_config::lease::PATIENCE, |held| {
                        held.contains(path)
                    })
                    .unwrap();
                !held.contains(path)
            }
            super::Take::Blocking => {
                drop(
                    RELEASED
                        .wait_while(held, |held| held.contains(path))
                        .unwrap(),
                );
                true
            }
        }
    }

    /// How many times a blocking take of each path has gone to sleep on
    /// its holder here: a take that wakes without a release to see sleeps
    /// again and counts again.
    static BLOCKED: Mutex<std::collections::BTreeMap<PathBuf, usize>> =
        Mutex::new(std::collections::BTreeMap::new());

    pub(super) fn blocked(path: &Path) -> usize {
        BLOCKED.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    pub(super) fn waited(path: &Path) -> bool {
        WAITED.lock().unwrap().contains(path)
    }

    /// Whether this process may go on to flock `path`: under
    /// [`super::Locking::Try`] not while it is held elsewhere, under
    /// [`super::Locking::Wait`] once it is released.
    pub(super) fn admits(path: &Path, locking: super::Locking) -> bool {
        let mut held = HELD.lock().unwrap();
        match locking {
            super::Locking::Try => !held.contains(path),
            super::Locking::Wait => {
                while held.contains(path) {
                    *BLOCKED
                        .lock()
                        .unwrap()
                        .entry(path.to_path_buf())
                        .or_default() += 1;
                    held = RELEASED.wait(held).unwrap();
                }
                true
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static ACQUISITIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Sidecar acquisitions this thread has attempted, held or not.
#[cfg(test)]
pub(crate) fn acquisitions() -> usize {
    ACQUISITIONS.with(std::cell::Cell::get)
}

impl Sidecar {
    /// Block until `path`'s lock is held.
    fn acquire(path: &Path, exclusive: bool) -> std::io::Result<Self> {
        Self::take(path, exclusive, Locking::Wait)?
            .ok_or_else(|| std::io::Error::other("a blocking sidecar take returned untaken"))
    }

    /// `Ok(None)` only under [`Locking::Try`], when another open file holds
    /// the lock; any other failure is an error.
    fn take(path: &Path, exclusive: bool, locking: Locking) -> std::io::Result<Option<Self>> {
        #[cfg(test)]
        ACQUISITIONS.with(|n| n.set(n.get() + 1));
        #[cfg(test)]
        if !elsewhere::admits(path, locking) {
            held_elsewhere(path, exclusive);
            return Ok(None);
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        let held = match (locking, exclusive) {
            (Locking::Try, true) => clank_user_config::lease::take_now(&file)?,
            (Locking::Try, false) => clank_user_config::lease::take_shared_now(&file)?,
            (Locking::Wait, _) => {
                let op = if exclusive {
                    rustix::fs::FlockOperation::LockExclusive
                } else {
                    rustix::fs::FlockOperation::LockShared
                };
                loop {
                    match rustix::fs::flock(&file, op) {
                        Ok(()) => break true,
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(e) => return Err(e.into()),
                    }
                }
            }
        };
        if !held {
            held_elsewhere(path, exclusive);
            return Ok(None);
        }
        Ok(Some(Self {
            _file: file,
            path: path.to_path_buf(),
            exclusive,
        }))
    }
}

/// One pass of reads by the monitor's loop or a wait client: how each read
/// takes its sidecar, and which sources' sidecars were held elsewhere.
/// Nothing is known this pass of a source it names: its items are absent,
/// which is neither empty nor handled.
#[derive(Debug, Default)]
pub(crate) struct Sidecars {
    locking: Locking,
    contended: std::cell::RefCell<std::collections::BTreeSet<String>>,
}

impl Sidecars {
    /// Reads that block on a held sidecar, as off-loop processes do.
    pub(crate) fn waiting() -> Self {
        Self::default()
    }

    /// Reads that never wait for a sidecar, as the monitor's loop does.
    pub(crate) fn never_waiting() -> Self {
        Self {
            locking: Locking::Try,
            ..Self::default()
        }
    }

    /// Whether some source was unavailable this pass.
    pub(crate) fn contended(&self) -> bool {
        !self.contended.borrow().is_empty()
    }

    /// The sources unavailable this pass, by the key their items present
    /// under.
    #[cfg(test)]
    pub(crate) fn unavailable(&self) -> std::collections::BTreeSet<String> {
        self.contended.borrow().clone()
    }

    /// `tried`, with `source` marked unavailable this pass when it was
    /// contended.
    pub(crate) fn note<T>(&self, source: &str, tried: Tried<T>) -> Tried<T> {
        if matches!(tried, Tried::Contended) {
            self.contended.borrow_mut().insert(source.to_owned());
        }
        tried
    }

    /// [`EventLog::read_rows`], taking the sidecar as this pass does;
    /// `source` names the log's items for [`Self::note`].
    pub(crate) fn read_rows(
        &self,
        log: &EventLog,
        source: &str,
    ) -> std::io::Result<Tried<Option<ReadRows>>> {
        let tried = match self.locking {
            Locking::Wait => Tried::Ran(log.read_rows()?),
            Locking::Try => match log.sidecar(false, Locking::Try)? {
                Some(held) => Tried::Ran(log.read_rows_held(&held)?),
                None => Tried::Contended,
            },
        };
        Ok(self.note(source, tried))
    }

    /// [`EventLog::read_timer_backlog`], taking the sidecar as this pass
    /// does; `source` names the log's items for [`Self::note`]. A
    /// contended recovering read publishes nothing, so recurring evidence
    /// is still synced before anything of it is shown.
    pub(crate) fn timer_backlog(
        &self,
        log: &mut EventLog,
        recover: bool,
        source: &str,
    ) -> std::io::Result<Tried<Option<ReadRows>>> {
        let tried = match self.locking {
            Locking::Wait => Tried::Ran(log.read_timer_backlog(recover)?),
            Locking::Try => match log.sidecar(log.timer_backlog_writes(recover), Locking::Try)? {
                Some(held) => Tried::Ran(log.read_timer_backlog_held(&held, recover)?),
                None => Tried::Contended,
            },
        };
        Ok(self.note(source, tried))
    }
}

/// The per-source INGEST LEASE (wal-single-ingest-writer): exactly one
/// process may run a source's transports (polling AND the realtime
/// relay) and append its primary records. Exclusive, NON-blocking —
/// a second wait finding it held tails the WAL instead of ingesting.
/// flock dies with the process, so a killed holder frees the lease
/// with no cleanup protocol. Distinct from the append/compaction data
/// lock: this is about ingest exclusivity, not I/O atomicity.
pub(crate) struct IngestLease {
    _file: std::fs::File,
}

/// Unlocked rather than only closed: the lock belongs to the open file,
/// and a child forked meanwhile holds a copy of its descriptor until its
/// exec, which would keep it locked past the drop.
impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self._file, rustix::fs::FlockOperation::Unlock);
    }
}

/// Unlocked rather than only closed, as [`Sidecar`] is.
impl Drop for IngestLease {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self._file, rustix::fs::FlockOperation::Unlock);
    }
}

impl IngestLease {
    /// `Ok(None)` = CONTENDED (another live process holds the lease —
    /// strictly EWOULDBLOCK); any other failure is a real error the
    /// caller must handle distinctly (codex 8bf682e: an unopenable
    /// dir must not read as "someone else is ingesting" and strand a
    /// tailer forever).
    pub(crate) fn try_acquire(
        events_dir: &Path,
        source_key: &str,
    ) -> std::io::Result<Option<IngestLease>> {
        Self::taking(events_dir, source_key, Take::Patient)
    }

    /// [`IngestLease::try_acquire`] in one attempt, for a caller that
    /// polls it and must not park its runtime thread in between.
    pub(crate) fn try_acquire_now(
        events_dir: &Path,
        source_key: &str,
    ) -> std::io::Result<Option<IngestLease>> {
        Self::taking(events_dir, source_key, Take::Now)
    }

    /// The lease for an acceptance, taken as `locking` says. Under
    /// [`Locking::Try`] one attempt, a held lease being
    /// [`Tried::Contended`] (I9); under [`Locking::Wait`]
    /// [`Self::try_acquire`]'s patience, a held lease being an error.
    pub(crate) fn for_acceptance(
        events_dir: &Path,
        source_key: &str,
        locking: Locking,
    ) -> std::io::Result<Tried<IngestLease>> {
        match locking {
            Locking::Try => Ok(match Self::try_acquire_now(events_dir, source_key)? {
                Some(lease) => Tried::Ran(lease),
                None => Tried::Contended,
            }),
            Locking::Wait => Self::try_acquire(events_dir, source_key)?
                .map(Tried::Ran)
                .ok_or_else(|| {
                    std::io::Error::other("ingest lease busy; retry on next owner wake")
                }),
        }
    }

    /// Block until the lease is free, then take it: the kernel wakes
    /// this when its holder lets go, by dropping it or by dying.
    pub(crate) fn wait(events_dir: &Path, source_key: &str) -> std::io::Result<IngestLease> {
        Self::taking(events_dir, source_key, Take::Blocking)?
            .ok_or_else(|| std::io::Error::other("a blocking take returned untaken"))
    }

    /// [`Self::wait`] on a thread of its own, answering on the receiver.
    /// A detached thread, not the runtime's blocking pool: a runtime
    /// shutting down waits for its pool, and this can wait on a holder
    /// for as long as the holder lives. A lease taken after the
    /// receiver is gone is dropped, and so released, at once.
    pub(crate) fn when_free(
        events_dir: &Path,
        source_key: &str,
    ) -> tokio::sync::oneshot::Receiver<std::io::Result<IngestLease>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (dir, key) = (events_dir.to_path_buf(), source_key.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(Self::wait(&dir, &key));
        });
        rx
    }

    fn path(events_dir: &Path, source_key: &str) -> PathBuf {
        events_dir.join(format!("{source_key}.ingest.lock"))
    }

    fn taking(
        events_dir: &Path,
        source_key: &str,
        take: Take,
    ) -> std::io::Result<Option<IngestLease>> {
        std::fs::create_dir_all(events_dir)?;
        let path = Self::path(events_dir, source_key);
        #[cfg(test)]
        if !elsewhere::admits_lease(&path, take) {
            if take == Take::Now {
                held_elsewhere(&path, true);
            }
            return Ok(None);
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)?;
        let taken = match take {
            Take::Now => clank_user_config::lease::take_now(&file)?,
            Take::Patient => clank_user_config::lease::take(&file)?,
            Take::Blocking => loop {
                match rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive) {
                    Ok(()) => break true,
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(e) => return Err(e.into()),
                }
            },
        };
        if !taken && take == Take::Now {
            held_elsewhere(&path, true);
        }
        Ok(taken.then_some(IngestLease { _file: file }))
    }
}

/// Locks a take that would not wait found held, each with whether it
/// wanted it exclusive, until a [`when_released`] for it sees it free.
/// What the monitor's loop waits on instead of a timer (I9, I10).
static HELD_ELSEWHERE: std::sync::Mutex<std::collections::BTreeMap<PathBuf, bool>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Take the exclusive flock of `file`, open at `path`, as `locking` says:
/// `false` only under [`Locking::Try`], when another open file holds it,
/// which is recorded for [`found_held`] so the monitor's loop waits for
/// its release (I9).
pub(crate) fn lock_exclusive(
    path: &Path,
    file: &std::fs::File,
    locking: Locking,
) -> std::io::Result<bool> {
    #[cfg(test)]
    if !elsewhere::admits(path, locking) {
        held_elsewhere(path, true);
        return Ok(false);
    }
    let held = match locking {
        Locking::Try => clank_user_config::lease::take_now(file)?,
        Locking::Wait => loop {
            match rustix::fs::flock(file, rustix::fs::FlockOperation::LockExclusive) {
                Ok(()) => break true,
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
        },
    };
    if !held {
        held_elsewhere(path, true);
    }
    Ok(held)
}

pub(crate) fn held_elsewhere(path: &Path, exclusive: bool) {
    *HELD_ELSEWHERE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(path.to_path_buf())
        .or_default() |= exclusive;
}

/// Every lock a take that would not wait has found held and no
/// [`when_released`] has yet seen free, with whether it was wanted
/// exclusive.
pub(crate) fn found_held() -> Vec<(PathBuf, bool)> {
    HELD_ELSEWHERE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|(path, exclusive)| (path.clone(), *exclusive))
        .collect()
}

/// Block until `path`'s lock could be taken as wanted, then let it go at
/// once: the kernel wakes a blocked flock when its holder lets go, by
/// unlocking or by dying, which is the only release notice there is.
///
/// Explicitly unlocked rather than only closed: the lock belongs to the
/// open file, and a child forked meanwhile holds a copy of its descriptor
/// until its exec, which would keep it locked past this return.
pub(crate) fn when_released(path: &Path, exclusive: bool) -> std::io::Result<()> {
    #[cfg(test)]
    elsewhere::admits(path, Locking::Wait);
    let waited = (|| {
        // A directory is locked through a read-only open: one cannot be
        // opened for writing.
        let file = match path.is_dir() {
            true => std::fs::File::open(path)?,
            false => std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(path)?,
        };
        let op = if exclusive {
            rustix::fs::FlockOperation::LockExclusive
        } else {
            rustix::fs::FlockOperation::LockShared
        };
        loop {
            match rustix::fs::flock(&file, op) {
                Ok(()) => break,
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        rustix::fs::flock(&file, rustix::fs::FlockOperation::Unlock)?;
        Ok(())
    })();
    HELD_ELSEWHERE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(path);
    waited
}

/// How an [`IngestLease`] take waits for a holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Take {
    /// Not at all.
    Now,
    /// For up to [`clank_user_config::lease::PATIENCE`].
    Patient,
    /// Until it lets go.
    Blocking,
}

/// The moment between a follower's watch on `events_dir` registering and
/// its read of the log: what a test does here is what a holder could do
/// in that gap.
#[cfg(not(test))]
pub(crate) fn follow_gap(_events_dir: &Path) {}

#[cfg(test)]
pub(crate) fn follow_gap(events_dir: &Path) {
    let hooks: Vec<_> = {
        let mut gaps = FOLLOW_GAPS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (ours, others) = std::mem::take(&mut *gaps)
            .into_iter()
            .partition(|(dir, _)| dir == events_dir);
        *gaps = others;
        ours
    };
    for (_, hook) in hooks {
        hook();
    }
}

/// What a test runs in [`follow_gap`], by events directory, once.
#[cfg(test)]
#[allow(clippy::type_complexity)]
pub(crate) static FOLLOW_GAPS: std::sync::Mutex<
    Vec<(std::path::PathBuf, Box<dyn FnOnce() + Send>)>,
> = std::sync::Mutex::new(Vec::new());

/// Changes to the entries of an events directory, as a follower waits
/// on them: an appended row, a new log, a released lease's file.
pub(crate) struct LogChanges {
    _watcher: crate::proc_identity::tree_watch::KernelWatcher,
    rx: tokio::sync::mpsc::UnboundedReceiver<Result<(), String>>,
}

impl LogChanges {
    pub(crate) fn watch(events_dir: &Path) -> std::io::Result<Self> {
        use notify::Watcher as _;
        std::fs::create_dir_all(events_dir)?;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        // A row is appended to its log in place.
        let mut watcher = crate::proc_identity::tree_watch::KernelWatcher::new(
            |path| path.extension().is_some_and(|ext| ext == "jsonl"),
            log_handler(tx),
        )?;
        watcher
            .watch(events_dir, notify::RecursiveMode::NonRecursive)
            .map_err(std::io::Error::other)?;
        Ok(Self {
            _watcher: watcher,
            rx,
        })
    }

    /// The next change, with any burst after it drained; or why the
    /// watch failed, after which it reports nothing more.
    pub(crate) async fn changed(&mut self) -> Result<(), String> {
        next_change(&mut self.rx).await
    }
}

/// What [`LogChanges`] hears: a change, or why its watch failed.
type LogNotes = tokio::sync::mpsc::UnboundedReceiver<Result<(), String>>;

/// [`LogChanges`]'s callback, apart from any backend so a test can
/// drive it with what one delivers.
fn log_handler(
    tx: tokio::sync::mpsc::UnboundedSender<Result<(), String>>,
) -> impl FnMut(notify::Result<notify::Event>) + Send + 'static {
    use crate::fs_notice::{Notice, notice};
    move |res: notify::Result<notify::Event>| match notice(&res) {
        Notice::Read => {}
        Notice::Changed(_) | Notice::Rescan => {
            let _ = tx.send(Ok(()));
        }
        Notice::Failed(why) => {
            let _ = tx.send(Err(why));
        }
    }
}

async fn next_change(rx: &mut LogNotes) -> Result<(), String> {
    let first = rx
        .recv()
        .await
        .unwrap_or_else(|| Err("its watcher stopped".to_string()));
    first?;
    while let Ok(next) = rx.try_recv() {
        next?;
    }
    Ok(())
}

/// The ingest-side WAL handle shared between the poll loop and the
/// coordinator's emission gate (both live on one task; the Mutex is
/// never held across an await). Every write degrades WARN-ONCE on IO
/// error and the wake still emits: a broken disk must not silence the
/// agent — the log is the belt, the emission is the product. The
/// tradeoff is deliberate: a crash after a failed append re-delivers
/// nothing for that event, exactly the pre-WAL behavior.
#[derive(Clone)]
pub(crate) struct SharedWal(std::sync::Arc<std::sync::Mutex<WalInner>>);

struct WalInner {
    log: Option<EventLog>,
    warned: bool,
}

impl SharedWal {
    pub(crate) fn new(log: Option<EventLog>) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(WalInner {
            log,
            warned: false,
        })))
    }

    /// No-op sink — the coordinator's test constructor writes nowhere.
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self::new(None)
    }

    #[cfg(test)]
    pub(crate) fn durability_of_a_write(
        &self,
        item: &WaitItem,
    ) -> crate::cli::event_source::Durability {
        self.inbox(Transport::Poll, None, None, None, item)
    }

    /// Returns whether the write LANDED, which is the one thing a
    /// reader presenting from the log cannot work out for itself.
    fn with(
        &self,
        f: impl FnOnce(&mut EventLog) -> std::io::Result<()>,
    ) -> crate::cli::event_source::Durability {
        use crate::cli::event_source::Durability;
        let mut inner = self.0.lock().unwrap();
        let warned = inner.warned;
        let Some(log) = inner.log.as_mut() else {
            // No log at all: nothing will ever hold this.
            return Durability::Transient;
        };
        match f(log) {
            Ok(()) => Durability::Logged,
            Err(e)
                if e.get_ref()
                    .is_some_and(|inner| inner.is::<crate::upgrade::Stale>()) =>
            {
                Durability::Refused
            }
            Err(e) => {
                if !warned {
                    eprintln!(
                        "wait: github event log write failed ({e}); continuing without durability"
                    );
                    inner.warned = true;
                }
                Durability::Transient
            }
        }
    }

    /// Append and attach the exact accepted copy; a failed append carries no key.
    pub(crate) fn selected_inbox(
        &self,
        transport: Transport,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &mut WaitItem,
        interrupt: Interrupt,
    ) -> crate::cli::event_source::Durability {
        let mut selected = None;
        let durability = self.with(|log| {
            let seq = log.append_interruptible_inbox(
                transport,
                feed_id,
                action_key,
                event_at,
                item,
                interrupt.clone(),
            )?;
            selected =
                Some(log.presentation_key(seq, transport, feed_id, action_key, event_at, item));
            Ok(())
        });
        if let Some(key) = selected {
            item.set_presentation(key);
        }
        durability
    }

    /// The atomic durable decision for a presentable event — call
    /// BEFORE emitting.
    #[cfg(test)]
    pub(crate) fn inbox(
        &self,
        transport: Transport,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
    ) -> crate::cli::event_source::Durability {
        self.interruptible_inbox(
            transport,
            feed_id,
            action_key,
            event_at,
            item,
            Interrupt::default(),
        )
    }

    #[cfg(test)]
    pub(crate) fn interruptible_inbox(
        &self,
        transport: Transport,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
        interrupt: Interrupt,
    ) -> crate::cli::event_source::Durability {
        self.with(|log| {
            log.append_interruptible_inbox(
                transport,
                feed_id,
                action_key,
                event_at,
                item,
                interrupt.clone(),
            )
            .map(|_| ())
        })
    }

    /// A pre-watch presentable event at baseline: payload kept for
    /// the timeline, born handled.
    pub(crate) fn baseline_inbox(
        &self,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
    ) {
        self.with(|log| {
            log.append_baseline_inbox(feed_id, action_key, event_at, item)
                .map(|_| ())
        });
    }

    /// The atomic durable decision for a non-presentable observation.
    pub(crate) fn obs(&self, feed_id: Option<&str>, action_key: Option<&str>, baseline: bool) {
        self.with(|log| log.append_observation(feed_id, action_key, baseline));
    }

    pub(crate) fn save_state(
        &self,
        etag: Option<&str>,
        poll_interval_floor: Option<u64>,
        feed_baselined: bool,
    ) {
        self.with(|log| log.save_state(etag, poll_interval_floor, feed_baselined));
    }

    pub(crate) fn compact(&self) {
        let mut inner = self.0.lock().unwrap();
        let warned = inner.warned;
        if let Some(log) = inner.log.as_mut() {
            match log.maybe_compact() {
                Ok(0) => {}
                Ok(n) => eprintln!(
                    "wait: github event log compaction dropped {n} record(s) from another \
                     clank version (retention cap)"
                ),
                Err(e) => {
                    if !warned {
                        eprintln!(
                            "wait: github event log write failed ({e}); continuing without \
                             durability"
                        );
                        inner.warned = true;
                    }
                }
            }
        }
    }
}

/// Handle on one (agent, source) log. The ingest side holds one of
/// these for the life of the wait; the ack CLI opens its own — both
/// funnel every write through the sidecar lock.
pub(crate) struct EventLog {
    log_path: PathBuf,
    state_path: PathBuf,
    lock_path: PathBuf,
    /// `None` = the seq namespace is exhausted (a record reserved
    /// `u64::MAX`); inbox appends fail cleanly rather than wrapping.
    next_seq: Option<u64>,
    /// Lines believed in the file (loaded + appended since), for the
    /// compaction trigger. Approximate is fine: compaction re-reads
    /// under the exclusive lock.
    lines: usize,
    /// Asked before every write of the log: a process that has seen a
    /// newer clank installed appends nothing to it.
    guard: crate::upgrade::Authority,
    /// Opened under a permit its caller holds, which every write here
    /// goes under instead of asking for one.
    held: bool,
    #[cfg(test)]
    sync_fault: std::cell::Cell<Option<DurableSync>>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
enum DurableSync {
    File,
    Directory,
}

pub(crate) fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl EventLog {
    /// The log `source_key` in `events_dir`, which is where it is stored:
    /// a selector naming a watch is resolved before this, and this reads
    /// no configuration. `source_key` must be filesystem-safe and stable
    /// for the source's identity (repo + config); the caller owns that
    /// derivation.
    pub(crate) fn open(events_dir: &Path, source_key: &str) -> std::io::Result<Self> {
        debug_assert!(
            crate::cli::watch_store::parse_watch_text(source_key).is_none(),
            "an unresolved watch selector `{source_key}` reached EventLog::open"
        );
        std::fs::create_dir_all(events_dir)?;
        Ok(Self {
            log_path: events_dir.join(format!("{source_key}.jsonl")),
            state_path: events_dir.join(format!("{source_key}.state.json")),
            lock_path: events_dir.join(format!("{source_key}.lock")),
            next_seq: Some(1),
            lines: 0,
            guard: crate::upgrade::process().clone(),
            held: false,
            #[cfg(test)]
            sync_fault: std::cell::Cell::new(None),
        })
    }

    /// Write under `held`, the permit of work already in flight, for as
    /// long as the caller keeps it: the record of a delivery is written
    /// even by a process that has since seen a newer clank installed.
    pub(crate) fn under(mut self, _held: &crate::upgrade::Permit) -> Self {
        self.held = true;
        self
    }

    /// What a write of the log goes under: nothing more when its caller
    /// holds a permit, else a new one, refused to a stale process.
    /// The permit an append takes for itself, taken now: held across a
    /// write's own checks, then given back to [`Self::under`], it leaves
    /// the append nothing to take.
    pub(crate) fn permit_for_writes(&self) -> std::io::Result<Option<crate::upgrade::Permit>> {
        self.permit()
    }

    fn permit(&self) -> std::io::Result<Option<crate::upgrade::Permit>> {
        match self.held {
            true => Ok(None),
            false => Ok(Some(self.guard.permit()?)),
        }
    }

    /// Answer to `authority` instead of this process's own.
    #[cfg(test)]
    pub(crate) fn guarded_by(mut self, authority: crate::upgrade::Authority) -> Self {
        self.guard = authority;
        self
    }

    /// Parse the raw log text into the THREE-way classification
    /// (event-log-format-compat). `Err(())` = interior GARBAGE (not
    /// JSON objects); a torn final line (unparseable AND unterminated)
    /// is dropped as a normal crash artifact. Well-formed objects this
    /// version can't interpret are [`Line::Foreign`] — skipped for
    /// semantics, preserved for custody, and their envelope `seq`
    /// still reserves the allocator namespace. Rows this version knows
    /// and retired are [`Line::Retired`]: not foreign, because no newer
    /// clank will ever give them meaning.
    fn parse(text: &str) -> Result<Vec<Line>, ()> {
        let mut out = Vec::new();
        let lines: Vec<&str> = text.split('\n').collect();
        let ends_with_newline = text.ends_with('\n') || text.is_empty();
        let n = lines.len();
        for (i, line) in lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let value = match serde_json::from_str::<serde_json::Value>(line) {
                Ok(v) if v.is_object() => v,
                // Only the physically-last, unterminated line may be
                // torn; any other non-object is real corruption.
                _ if i == n - 1 && !ends_with_newline => continue,
                _ => return Err(()),
            };
            if let Some(seq) = retired_seq(&value) {
                out.push(Line::Retired { seq });
                continue;
            }
            // Known iff the kind parses fully AND its version is one
            // this binary understands. A recognized `t` whose fields
            // no longer parse is FOREIGN, not corruption — additive
            // evolution must never destroy a log.
            let known = serde_json::from_value::<Record>(value.clone())
                .ok()
                .filter(Record::understood);
            match known {
                Some(r) => out.push(Line::Known(Box::new(r))),
                None => out.push(Line::Foreign {
                    raw: (*line).to_string(),
                    seq: value.get("seq").and_then(serde_json::Value::as_u64),
                }),
            }
        }
        Ok(out)
    }

    /// Fold parsed lines into load state. Foreign lines contribute
    /// exactly their envelope: the `seq` reservation and a count for
    /// the caller's one warning — never horizons or backlog.
    fn fold(lines_in: Vec<Line>) -> FoldOut {
        // All ack selectors up front — coverage is answered ONLY by
        // the shared matcher (wal-single-ingest-writer).
        let mut acks = message::operation_acks(&lines_in);
        for l in &lines_in {
            if let Line::Known(r) = l
                && let Record::Ack { seq, ident, .. } = r.as_ref()
            {
                acks.push((*seq, ident.clone()));
            }
        }
        // (seq, ident) is the first-class event key: physical rows
        // GROUP under it — identities union into the horizons
        // (whichever copy carried them), baseline aggregates over ALL
        // copies, and one live uncovered copy keeps the group open.
        // First-occurrence skipping would be append-order dependent
        // (codex 20cdd09: a baseline copy first must not hide a live
        // copy; a relay copy first must not lose its poll twin's
        // feed id).
        struct Group {
            seq: u64,
            ident: String,
            item: WaitItem,
            all_baseline: bool,
        }
        let mut groups: Vec<Group> = Vec::new();
        let mut by_key: std::collections::HashMap<(u64, String), usize> =
            std::collections::HashMap::new();
        let mut pushed_ids: std::collections::HashSet<(usize, String)> =
            std::collections::HashSet::new();
        let mut feed_ids = Vec::new();
        let mut action_keys = Vec::new();
        let mut max_seq = 0u64;
        let mut foreign = 0usize;
        let mut pending_replies = Vec::new();
        let lines = lines_in.len();
        for l in lines_in {
            let r = match l {
                Line::Known(r) => *r,
                Line::Foreign { seq, .. } => {
                    foreign += 1;
                    if let Some(seq) = seq {
                        max_seq = max_seq.max(seq);
                    }
                    continue;
                }
                Line::Retired { seq } => {
                    max_seq = max_seq.max(seq);
                    continue;
                }
            };
            match r {
                Record::Inbox {
                    seq,
                    feed_id,
                    action_key,
                    baseline,
                    event_at,
                    transport,
                    item,
                    ..
                } => {
                    max_seq = max_seq.max(seq);
                    let ident = logical_ident(
                        feed_id.as_deref(),
                        action_key.as_deref(),
                        event_at,
                        transport,
                        &item,
                    );
                    let gi = *by_key.entry((seq, ident.clone())).or_insert_with(|| {
                        groups.push(Group {
                            seq,
                            ident,
                            item,
                            all_baseline: true,
                        });
                        groups.len() - 1
                    });
                    groups[gi].all_baseline &= baseline;
                    // Union of durable identities, deduped per group,
                    // in encounter order.
                    if let Some(id) = feed_id
                        && pushed_ids.insert((gi, format!("f{id}")))
                    {
                        feed_ids.push(id);
                    }
                    if let Some(k) = action_key
                        && pushed_ids.insert((gi, format!("k{k}")))
                    {
                        action_keys.push(k);
                    }
                }
                Record::Obs {
                    feed_id,
                    action_key,
                    ..
                } => {
                    if let Some(id) = feed_id {
                        feed_ids.push(id);
                    }
                    if let Some(k) = action_key {
                        action_keys.push(k);
                    }
                }
                Record::Ack { .. } | Record::RelayOverflow { .. } => {}
                Record::Interrupt { seq, .. }
                | Record::Presentation { seq, .. }
                | Record::MessageHistoryPruned { seq, .. } => {
                    max_seq = max_seq.max(seq);
                }
                Record::TimerProgress { seq, .. } => {
                    max_seq = max_seq.max(seq);
                }
                Record::ReplyIntent { seq, ident, .. } => {
                    max_seq = max_seq.max(seq);
                    pending_replies.push((seq, ident));
                }
                Record::ReplyOperation {
                    seq,
                    operation,
                    receipt,
                    ..
                } => {
                    max_seq = max_seq.max(seq);
                    if operation.acknowledge && receipt.is_none() {
                        pending_replies.push((operation.original_seq, operation.original_ident));
                    }
                }
                Record::MessageReceipt { seq, .. } => {
                    max_seq = max_seq.max(seq);
                }
            }
        }
        for key in pending_replies {
            if let Some(&index) = by_key.get(&key) {
                mark_pending_reply(&mut groups[index].item);
            }
        }
        let mut unhandled: Vec<InboxEntry> = groups
            .into_iter()
            .filter(|g| {
                let covered = acks
                    .iter()
                    .any(|(a, i)| ack_covers(*a, i.as_deref(), g.seq, &g.ident));
                !g.all_baseline && !covered
            })
            .map(|g| InboxEntry {
                seq: g.seq,
                ident: g.ident,
                item: g.item,
            })
            .collect();
        unhandled.sort_by_key(|e| e.seq);
        let cap_tail = |v: &mut Vec<String>| {
            if v.len() > LOG_IDENTITY_CAP {
                v.drain(..v.len() - LOG_IDENTITY_CAP);
            }
        };
        cap_tail(&mut feed_ids);
        cap_tail(&mut action_keys);
        FoldOut {
            unhandled,
            feed_ids,
            action_keys,
            max_seq,
            lines,
            foreign,
        }
    }

    /// Inspector read for the `clank events` CLI and the timeline
    /// layer: every inbox entry with its ack status, append order,
    /// plus the count of FOREIGN records skipped (the viewer's
    /// foreign-notice needs it — codex 92e9deb). READ-ONLY — unlike
    /// [`load`] it never quarantines (an inspector must not mutate the
    /// ingest side's artifacts); interior corruption is `Ok(None)` for
    /// the caller to report.
    pub(crate) fn read_rows(&self) -> std::io::Result<Option<ReadRows>> {
        let _lock = Sidecar::acquire(&self.lock_path, false).ok();
        self.read_rows_unlocked()
    }

    /// [`Self::read_rows`] under the operation's held sidecar.
    pub(crate) fn read_rows_held(&self, held: &Sidecar) -> std::io::Result<Option<ReadRows>> {
        self.holds(held, false);
        self.read_rows_unlocked()
    }

    /// This log's sidecar lock, taken as `locking` says: `Ok(None)` only
    /// under [`Locking::Try`], when another open file holds it. An operation
    /// takes it once, first, and passes it to every step.
    pub(crate) fn sidecar(
        &self,
        exclusive: bool,
        locking: Locking,
    ) -> std::io::Result<Option<Sidecar>> {
        Sidecar::take(&self.lock_path, exclusive, locking)
    }

    fn holds(&self, held: &Sidecar, exclusive: bool) {
        debug_assert_eq!(held.path, self.lock_path, "another log's sidecar");
        debug_assert!(
            held.exclusive || !exclusive,
            "a shared sidecar for an exclusive step"
        );
    }

    /// All retained producer IDs, without the replay cursor's horizon. Native
    /// timers checkpoint this evidence before permitting compaction. Unknown
    /// semantics or corruption cannot authorize a fresh occurrence.
    #[cfg(test)]
    pub(crate) fn retained_timer_ids(&self) -> std::io::Result<Vec<String>> {
        self.retained_timer_ids_held(&Sidecar::acquire(&self.lock_path, false)?)
    }

    /// [`Self::retained_timer_ids`] under the operation's held sidecar.
    pub(crate) fn retained_timer_ids_held(&self, held: &Sidecar) -> std::io::Result<Vec<String>> {
        self.holds(held, false);
        let text = match std::fs::read_to_string(&self.log_path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        Self::retained_timer_ids_in(&text)
    }

    /// [`Self::retained_timer_ids`] of a WAL's text, for an inspector
    /// that must take no lock and open nothing for writing.
    pub(crate) fn retained_timer_ids_in(text: &str) -> std::io::Result<Vec<String>> {
        let lines = Self::parse(text)
            .map_err(|_| std::io::Error::other("corrupt timer WAL; repair required"))?;
        let mut ids = std::collections::BTreeSet::new();
        for line in lines {
            match line {
                Line::Known(record) => match *record {
                    Record::Inbox {
                        transport: Transport::Timer,
                        feed_id: Some(id),
                        item:
                            WaitItem::TimerEvent {
                                id: ref item_id, ..
                            },
                        ..
                    } if &id == item_id => {
                        ids.insert(id);
                    }
                    Record::Obs {
                        feed_id: Some(id), ..
                    } => {
                        ids.insert(id);
                    }
                    Record::Ack { reply: None, .. }
                    | Record::Interrupt { .. }
                    | Record::Presentation { .. } => {}
                    _ => {
                        return Err(std::io::Error::other(
                            "unexpected timer WAL semantics; repair required",
                        ));
                    }
                },
                Line::Foreign { .. } | Line::Retired { .. } => {
                    return Err(std::io::Error::other(
                        "foreign timer WAL record; repair required",
                    ));
                }
            }
        }
        Ok(ids.into_iter().collect())
    }

    fn read_rows_unlocked(&self) -> std::io::Result<Option<ReadRows>> {
        let text = {
            match std::fs::read_to_string(&self.log_path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Some(ReadRows {
                        outgoing_replies: Vec::new(),
                        rows: Vec::new(),
                        foreign: 0,
                    }));
                }
                Err(e) => return Err(e),
            }
        };
        let Ok(lines_in) = Self::parse(&text) else {
            return Ok(None);
        };
        if self.is_recurring_key() && !lines_in.is_empty() {
            self.validate_recurring_inspection(&lines_in)?;
        }
        let mut operations: std::collections::BTreeMap<(u64, String), Vec<ReplyOperationState>> =
            std::collections::BTreeMap::new();
        let mut outgoing_replies = Vec::new();
        for state in message::operations(&lines_in)? {
            if state.receipt.is_some() {
                outgoing_replies.push(state.clone());
            }
            operations
                .entry((
                    state.operation.original_seq,
                    state.operation.original_ident.clone(),
                ))
                .or_default()
                .push(state);
        }
        let mut acks: Vec<(u64, Option<String>)> = lines_in
            .iter()
            .filter_map(|l| match l {
                Line::Known(r) => match r.as_ref() {
                    Record::Ack { seq, ident, .. } => Some((*seq, ident.clone())),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        acks.extend(
            operations
                .values()
                .flatten()
                .filter(|s| s.operation.acknowledge && s.receipt.is_some())
                .map(|s| {
                    (
                        s.operation.original_seq,
                        Some(s.operation.original_ident.clone()),
                    )
                }),
        );
        let foreign = lines_in
            .iter()
            .filter(|l| matches!(l, Line::Foreign { .. }))
            .count();
        let mut replies = std::collections::HashMap::new();
        let mut interrupts = std::collections::HashMap::new();
        let mut presentations = std::collections::HashMap::new();
        let mut pruned = std::collections::BTreeSet::new();
        for line in &lines_in {
            if let Line::Known(record) = line {
                match record.as_ref() {
                    Record::MessageHistoryPruned { seq, ident, .. } => {
                        pruned.insert((*seq, ident.clone()));
                    }
                    Record::Presentation { seq, ident, at, .. } => {
                        presentations.entry((*seq, ident.clone())).or_insert(*at);
                    }
                    Record::Interrupt {
                        seq,
                        ident,
                        at,
                        outcome,
                        ..
                    } => {
                        interrupts.insert(
                            (*seq, ident.clone()),
                            InterruptAttempt {
                                at: *at,
                                outcome: outcome.clone(),
                            },
                        );
                    }
                    Record::ReplyIntent {
                        seq, ident, reply, ..
                    } => {
                        replies
                            .entry((*seq, ident.clone()))
                            .or_insert((reply.clone(), false));
                    }
                    Record::Ack {
                        seq,
                        ident: Some(ident),
                        reply: Some(reply),
                        ..
                    } => {
                        replies.insert((*seq, ident.clone()), (reply.clone(), true));
                    }
                    _ => {}
                }
            }
        }
        // Grouped by the (seq, ident) event key like fold: one display
        // row per logical event, identities unioned (first Some wins),
        // baseline aggregated over all copies, acked only when
        // baseline-aggregate or matcher-covered (codex 20cdd09).
        let mut by_key: std::collections::HashMap<(u64, String), usize> =
            std::collections::HashMap::new();
        let mut rows: Vec<EventRow> = Vec::new();
        for l in lines_in {
            if let Line::Known(r) = l
                && let Record::Inbox {
                    seq,
                    at,
                    event_at,
                    baseline,
                    interrupt,
                    interrupt_hint,
                    transport,
                    feed_id,
                    action_key,
                    item,
                    ..
                } = *r
            {
                let ident = logical_ident(
                    feed_id.as_deref(),
                    action_key.as_deref(),
                    event_at,
                    transport,
                    &item,
                );
                match by_key.entry((seq, ident.clone())) {
                    std::collections::hash_map::Entry::Vacant(v) => {
                        v.insert(rows.len());
                        rows.push(EventRow {
                            replies: Vec::new(),
                            reply_history_pruned: false,
                            interrupt,
                            interrupt_hint,
                            interrupt_attempt: None,
                            seq,
                            at,
                            event_at,
                            transport,
                            woken_at: None,
                            acked: false, // resolved below
                            reply: None,
                            reply_accepted: false,
                            baseline,
                            ident,
                            feed_id,
                            action_key,
                            item,
                        });
                    }
                    std::collections::hash_map::Entry::Occupied(o) => {
                        let row = &mut rows[*o.get()];
                        row.baseline &= baseline;
                        // Conflicting physical copies must not manufacture
                        // permission to interrupt an old, ordinary event.
                        row.interrupt &= interrupt;
                        // Copies that disagree on the words keep none.
                        if row.interrupt_hint != interrupt_hint {
                            row.interrupt_hint = None;
                        }
                        if row.feed_id.is_none() {
                            row.feed_id = feed_id;
                        }
                        if row.action_key.is_none() {
                            row.action_key = action_key;
                        }
                        if row.event_at.is_none() {
                            row.event_at = event_at;
                        }
                    }
                }
            }
        }
        for row in &mut rows {
            let covered = acks
                .iter()
                .any(|(a, i)| ack_covers(*a, i.as_deref(), row.seq, &row.ident));
            row.acked = row.baseline || covered;
            row.woken_at = presentations.remove(&(row.seq, row.ident.clone()));
            row.reply_history_pruned = pruned.contains(&(row.seq, row.ident.clone()));
            row.replies = operations
                .remove(&(row.seq, row.ident.clone()))
                .unwrap_or_default();
            if !row.acked
                && row
                    .replies
                    .iter()
                    .any(|s| s.receipt.is_none() && s.operation.acknowledge)
            {
                mark_pending_reply(&mut row.item);
            }
            row.interrupt_attempt = interrupts.remove(&(row.seq, row.ident.clone()));
            if let Some((reply, accepted)) = replies.remove(&(row.seq, row.ident.clone())) {
                row.reply = Some(reply);
                row.reply_accepted = accepted;
                if !row.acked {
                    mark_pending_reply(&mut row.item);
                }
            }
        }
        rows.sort_by_key(|r| r.seq);
        Ok(Some(ReadRows {
            rows,
            foreign,
            outgoing_replies,
        }))
    }

    /// Read both artifacts. Never fails: every failure mode maps to
    /// the plan's degradation (torn tail dropped, interior corruption
    /// quarantined to `<log>.corrupt`, corrupt state resets cache
    /// only).
    pub(crate) fn load(&mut self) -> LoadedLog {
        self.load_with(None)
    }

    /// [`Self::load`] under the operation's held sidecar. Quarantine moves
    /// the log, so a shared guard leaves a corrupt one for a later load.
    pub(crate) fn load_held(&mut self, held: &Sidecar) -> LoadedLog {
        self.holds(held, false);
        self.load_with(Some(held))
    }

    fn load_with(&mut self, held: Option<&Sidecar>) -> LoadedLog {
        let mut out = LoadedLog::default();
        match std::fs::read_to_string(&self.state_path) {
            Ok(text) => match serde_json::from_str::<StateFile>(&text) {
                Ok(s) => {
                    out.etag = s.etag;
                    out.poll_interval_floor = s.poll_interval_floor;
                    out.feed_baselined = s.feed_baselined;
                }
                Err(_) => out.state_corrupt = true,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => out.state_corrupt = true,
        }
        let text = {
            let _lock = held
                .is_none()
                .then(|| Sidecar::acquire(&self.lock_path, false).ok());
            match std::fs::read_to_string(&self.log_path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return out,
                Err(_) => return out,
            }
        };
        match Self::parse(&text) {
            Ok(lines_in) => {
                let folded = Self::fold(lines_in);
                // Warm needs at least one KNOWN record: an all-foreign
                // log (a future format under this binary's custody)
                // must baseline, not reconcile against an empty cursor
                // and replay the feed's history as wakes.
                out.warm = folded.lines > folded.foreign;
                out.unhandled = folded.unhandled;
                out.feed_ids = folded.feed_ids;
                out.action_keys = folded.action_keys;
                out.foreign = folded.foreign;
                // The framing domain includes u64::MAX (a foreign
                // record may carry it) — exhaustion must be a clean
                // append error, never a wrap or panic (codex 777eee9).
                self.next_seq = folded.max_seq.checked_add(1);
                self.lines = folded.lines;
            }
            Err(()) => {
                // Quarantine preserves the evidence and stops the
                // corrupt file from re-tripping every arm. It MOVES
                // the log, so it needs the EXCLUSIVE lock — a
                // shared-lock appender must never be mid-write into
                // the inode being renamed (codex 66c8579). Re-parse
                // under the lock: the corruption verdict must be
                // about the bytes we're about to move, not a stale
                // read. If the lock can't be had, leave the file for
                // a later arm — baselining is safe either way.
                let exclusive = match held {
                    Some(held) => held.exclusive.then_some(None),
                    None => Sidecar::acquire(&self.lock_path, true).ok().map(Some),
                };
                if let Some(_lock) = exclusive
                    && let Ok(text) = std::fs::read_to_string(&self.log_path)
                    && Self::parse(&text).is_err()
                {
                    let _ = std::fs::rename(
                        &self.log_path,
                        self.log_path.with_extension("jsonl.corrupt"),
                    );
                }
                out.log_quarantined = true;
            }
        }
        out
    }

    fn append(&mut self, record: &Record) -> std::io::Result<()> {
        let _lock = Sidecar::acquire(&self.lock_path, false)?;
        self.append_unlocked(record)
    }

    /// [`Self::append`] under the operation's held sidecar, or under its
    /// own shared one for `None`.
    fn append_under(&mut self, held: Option<&Sidecar>, record: &Record) -> std::io::Result<()> {
        match held {
            Some(held) => {
                self.holds(held, false);
                self.append_unlocked(record)
            }
            None => self.append(record),
        }
    }

    fn append_unlocked(&mut self, record: &Record) -> std::io::Result<()> {
        let _permit = self.permit()?;
        // Open AFTER the lock: the fd must name the current inode,
        // never one a compactor just renamed away.
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)?;
        let mut line = serde_json::to_string(record).map_err(std::io::Error::other)?;
        line.push('\n');
        f.write_all(line.as_bytes())?;
        self.lines += 1;
        Ok(())
    }

    /// The single atomic durable decision for a presentable event —
    /// call BEFORE emitting the item.
    pub(crate) fn source_key(&self) -> &str {
        self.log_path.file_stem().unwrap().to_str().unwrap()
    }
    pub(crate) fn presentation_key(
        &self,
        seq: u64,
        transport: Transport,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
    ) -> clank_core::wait::EventPresentation {
        clank_core::wait::EventPresentation {
            source: self
                .log_path
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            seq,
            ident: logical_ident(feed_id, action_key, event_at, transport, item),
        }
    }

    #[cfg(test)]
    pub(crate) fn append_inbox(
        &mut self,
        transport: Transport,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
    ) -> std::io::Result<u64> {
        self.append_inbox_record(
            None,
            transport,
            feed_id,
            action_key,
            event_at,
            item,
            false,
            Interrupt::default(),
        )
    }

    pub(crate) fn append_interruptible_inbox(
        &mut self,
        transport: Transport,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
        interrupt: Interrupt,
    ) -> std::io::Result<u64> {
        self.append_inbox_record(
            None, transport, feed_id, action_key, event_at, item, false, interrupt,
        )
    }

    /// [`Self::append_interruptible_inbox`] under the operation's held
    /// sidecar.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_interruptible_inbox_held(
        &mut self,
        held: &Sidecar,
        transport: Transport,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
        interrupt: Interrupt,
    ) -> std::io::Result<u64> {
        self.append_inbox_record(
            Some(held),
            transport,
            feed_id,
            action_key,
            event_at,
            item,
            false,
            interrupt,
        )
    }

    /// A pre-watch event at baseline: full payload, BORN HANDLED —
    /// one atomic append, never backlog (github-watch-resilience).
    pub(crate) fn append_baseline_inbox(
        &mut self,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
    ) -> std::io::Result<u64> {
        self.append_inbox_record(
            None,
            Transport::Poll,
            feed_id,
            action_key,
            event_at,
            item,
            true,
            Interrupt::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_inbox_record(
        &mut self,
        held: Option<&Sidecar>,
        transport: Transport,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        event_at: Option<u64>,
        item: &WaitItem,
        baseline: bool,
        interrupt: Interrupt,
    ) -> std::io::Result<u64> {
        if item.presentation().is_some() {
            return Err(std::io::Error::other(
                "presentation metadata is not an inbox payload",
            ));
        }
        if let WaitItem::Message {
            requires_reply: true,
            reply_route,
            ..
        } = item
            && (reply_route.is_none() || transport != Transport::Message || baseline)
        {
            return Err(std::io::Error::other(
                "reply-required message needs a concrete route and a live message inbox",
            ));
        }
        let Some(seq) = self.next_seq else {
            return Err(std::io::Error::other(
                "event-log seq namespace exhausted (a record reserves u64::MAX)",
            ));
        };
        self.append_under(
            held,
            &Record::Inbox {
                v: if matches!(
                    item,
                    WaitItem::Message {
                        requires_reply: true,
                        ..
                    }
                ) {
                    REPLY_REQUIRED_MESSAGE_V
                } else {
                    CURRENT_V
                },
                seq,
                at: now_epoch(),
                event_at,
                baseline,
                interrupt: interrupt.on,
                interrupt_hint: interrupt.hint,
                transport,
                feed_id: feed_id.map(str::to_owned),
                action_key: action_key.map(str::to_owned),
                item: item.clone(),
            },
        )?;
        self.next_seq = seq.checked_add(1);
        Ok(seq)
    }

    /// The single atomic durable decision for a NON-presentable
    /// observation (filtered / own action / unclassifiable / deduped /
    /// baseline).
    pub(crate) fn append_observation(
        &mut self,
        feed_id: Option<&str>,
        action_key: Option<&str>,
        baseline: bool,
    ) -> std::io::Result<()> {
        self.append(&Record::Obs {
            v: CURRENT_V,
            at: now_epoch(),
            feed_id: feed_id.map(str::to_owned),
            action_key: action_key.map(str::to_owned),
            baseline,
        })
    }

    #[cfg(test)]
    pub(crate) fn append_ack(&mut self, seq: u64) -> std::io::Result<()> {
        self.append_ack_selector(seq, None)
    }

    /// A DISCRIMINATED ack: covers only rows whose logical identity
    /// equals `ident` (damaged same-seq-distinct-events logs).
    #[cfg(test)]
    pub(crate) fn append_ack_ident(&mut self, seq: u64, ident: &str) -> std::io::Result<()> {
        self.append_ack_selector(seq, Some(ident))
    }

    /// Revalidate under the write lock. An answer may have started since a
    /// batch was resolved; plain ack must not retire that pending transaction.
    pub(crate) fn append_checked_ack(&mut self, seq: u64, ident: &str) -> std::io::Result<()> {
        let _lock = Sidecar::acquire(&self.lock_path, true)?;
        let row = self.reply_target(seq, ident)?;
        if matches!(
            &row.item,
            WaitItem::TimerEvent {
                recurrence: Some(_),
                ..
            }
        ) {
            // Coverage is the timer's clock to judge, as acceptance is.
            return self.append_recurring_ack_unlocked(
                seq,
                ident,
                crate::cli::timer_source::wall_now(),
            );
        }
        if row.acked {
            return Ok(());
        }
        if row.reply.is_some()
            || row
                .item
                .event_view()
                .is_some_and(|view| view.requires_reply)
        {
            return Err(std::io::Error::other(
                "event requires a reply; plain acknowledgement is refused",
            ));
        }
        self.append_unlocked(&Record::Ack {
            v: CURRENT_V,
            seq,
            at: now_epoch(),
            ident: Some(ident.into()),
            reply: None,
        })
    }

    #[cfg(test)]
    fn append_ack_selector(&mut self, seq: u64, ident: Option<&str>) -> std::io::Result<()> {
        self.append(&Record::Ack {
            v: CURRENT_V,
            seq,
            at: now_epoch(),
            ident: ident.map(str::to_owned),
            reply: None,
        })
    }

    /// Caller holds the logical event's dispatch lease, not the data lock.
    /// Keep the read/check/append atomic against compaction and other writers.
    pub(crate) fn append_reply_intent(
        &mut self,
        seq: u64,
        ident: &str,
        reply: &EventReply,
    ) -> std::io::Result<bool> {
        let _lock = Sidecar::acquire(&self.lock_path, true)?;
        let row = self.reply_target(seq, ident)?;
        if row.reply.as_ref().is_some_and(|stored| stored != reply) {
            return Err(std::io::Error::other(
                "event already has a different reply intent",
            ));
        }
        if row.acked && !row.reply_accepted {
            return Err(std::io::Error::other(
                "event was acknowledged before its reply was recorded",
            ));
        }
        if row.acked || row.reply.is_some() {
            // A prior append may have written a complete record but failed its
            // sync. Seeing it on retry does not yet make it durable.
            self.sync_existing_log()?;
            return Ok(false);
        }
        self.append_durable_unlocked(&Record::ReplyIntent {
            v: CURRENT_V,
            seq,
            ident: ident.into(),
            at: now_epoch(),
            reply: reply.clone(),
        })?;
        Ok(true)
    }

    pub(crate) fn accept_reply(
        &mut self,
        seq: u64,
        ident: &str,
        reply: &EventReply,
    ) -> std::io::Result<bool> {
        let _lock = Sidecar::acquire(&self.lock_path, true)?;
        let row = self.reply_target(seq, ident)?;
        if row.reply.as_ref() != Some(reply) {
            return Err(std::io::Error::other(
                "reply intent changed or disappeared; refusing retirement",
            ));
        }
        if row.reply_accepted {
            self.sync_existing_log()?;
            return Ok(false);
        }
        self.append_durable_unlocked(&Record::Ack {
            v: CURRENT_V,
            seq,
            at: now_epoch(),
            ident: Some(ident.into()),
            reply: Some(reply.clone()),
        })?;
        Ok(true)
    }

    fn reply_target(&self, seq: u64, ident: &str) -> std::io::Result<EventRow> {
        self.read_rows_unlocked()?
            .ok_or_else(|| std::io::Error::other("event log is corrupt"))?
            .rows
            .into_iter()
            .find(|row| row.seq == seq && row.ident == ident)
            .ok_or_else(|| std::io::Error::other("event disappeared; refusing reply"))
    }

    fn sync_existing_log(&self) -> std::io::Result<()> {
        self.sync_durable_file(&self.repaired_log_file()?)?;
        self.sync_durable_directory()
    }

    #[cfg(test)]
    fn check_sync(&self, boundary: DurableSync) -> std::io::Result<()> {
        if self.sync_fault.get() == Some(boundary) {
            return Err(std::io::Error::other("injected durability sync failure"));
        }
        Ok(())
    }

    fn sync_durable_file(&self, file: &std::fs::File) -> std::io::Result<()> {
        #[cfg(test)]
        self.check_sync(DurableSync::File)?;
        file.sync_data()
    }

    fn sync_durable_directory(&self) -> std::io::Result<()> {
        #[cfg(test)]
        self.check_sync(DurableSync::Directory)?;
        if let Some(parent) = self.log_path.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }

    /// Explicit reply transactions are synced before their external effect.
    /// Repair a crash-torn final line before appending a retry or acceptance.
    fn append_durable_unlocked(&mut self, record: &Record) -> std::io::Result<()> {
        self.append_durable_batch_unlocked(std::slice::from_ref(record))
    }

    fn append_durable_batch_unlocked(&mut self, records: &[Record]) -> std::io::Result<()> {
        let file = self.repaired_log_file()?;
        let mut writer = std::io::BufWriter::new(&file);
        for record in records {
            serde_json::to_writer(&mut writer, record).map_err(std::io::Error::other)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        self.sync_durable_file(&file)?;
        self.sync_durable_directory()?;
        self.lines += records.len();
        Ok(())
    }

    /// Caller holds the exclusive append lock. Even a no-op retry repairs the
    /// framing before another producer can append after a crash-torn tail.
    fn repaired_log_file(&self) -> std::io::Result<std::fs::File> {
        let _permit = self.permit()?;
        let bytes = match std::fs::read(&self.log_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.log_path)?;
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            let start = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            if serde_json::from_slice::<serde_json::Value>(&bytes[start..]).is_ok() {
                file.write_all(b"\n")?;
            } else {
                file.set_len(start as u64)?;
            }
        }
        Ok(file)
    }

    /// Atomic rewrite (tmp + rename); failed ticks simply don't call
    /// this.
    pub(crate) fn save_state(
        &self,
        etag: Option<&str>,
        poll_interval_floor: Option<u64>,
        feed_baselined: bool,
    ) -> std::io::Result<()> {
        let _permit = self.permit()?;
        let state = StateFile {
            etag: etag.map(str::to_owned),
            poll_interval_floor,
            feed_baselined: Some(feed_baselined),
            saved_at: now_epoch(),
        };
        let tmp = self.state_path.with_extension("json.tmp");
        std::fs::write(
            &tmp,
            serde_json::to_vec(&state).map_err(std::io::Error::other)?,
        )?;
        std::fs::rename(&tmp, &self.state_path)
    }

    /// Compact when the file has grown past [`COMPACT_AT`]: under the
    /// EXCLUSIVE sidecar lock, fold acked inbox records down to
    /// identity-only `obs` records, keep the newest
    /// [`LOG_IDENTITY_CAP`] identities, ALL unhandled inbox records
    /// (any age), and FOREIGN lines byte-verbatim (EXACTLY the newest
    /// [`LOG_IDENTITY_CAP`]; a dropped line's seq reservation dies
    /// with the identity it protected), then replace the file by
    /// rename. Appenders hold the lock shared and open after
    /// acquiring it, so nothing races the replacement. Returns the
    /// number of foreign lines dropped (caller reports).
    pub(crate) fn maybe_compact(&mut self) -> std::io::Result<usize> {
        if self.lines < COMPACT_AT {
            return Ok(0);
        }
        self.compact_held(&Sidecar::acquire(&self.lock_path, true)?)
    }

    /// [`Self::maybe_compact`] under the operation's held exclusive sidecar.
    pub(crate) fn maybe_compact_held(&mut self, held: &Sidecar) -> std::io::Result<usize> {
        if self.lines < COMPACT_AT {
            return Ok(0);
        }
        self.compact_held(held)
    }

    fn compact_held(&mut self, held: &Sidecar) -> std::io::Result<usize> {
        self.holds(held, true);
        if self.is_recurring_key() {
            return self.compact_recurring_unlocked();
        }
        let text = match std::fs::read_to_string(&self.log_path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };
        let Ok(lines_in) = Self::parse(&text) else {
            // Corruption is load's problem; don't compound it here.
            return Ok(0);
        };
        let message_lines = lines_in.clone();
        // Coverage is answered ONLY by the shared matcher over the
        // canonical identity — never seq-keyed (codex 77b5d97: a
        // discriminated ack against two colliding rows must handle
        // exactly its row, through rewrite and reload).
        let mut acks: Vec<(u64, Option<String>, Record)> = lines_in
            .iter()
            .filter_map(|l| match l {
                Line::Known(r) => match r.as_ref() {
                    Record::Ack { seq, ident, .. } => Some((*seq, ident.clone(), (**r).clone())),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        for (seq, ident) in message::operation_acks(&message_lines) {
            acks.push((
                seq,
                ident.clone(),
                Record::Ack {
                    v: CURRENT_V,
                    seq,
                    at: now_epoch(),
                    ident,
                    reply: None,
                },
            ));
        }
        // Pass 1: GROUP physical rows by the (seq, ident) event key —
        // the same grouped state fold builds (codex 20cdd09). Every
        // physical row of a kept group is rewritten VERBATIM (the
        // read side re-groups), so no copy's identities are lost;
        // folded groups contribute the UNION of their copies'
        // identities.
        struct CGroup {
            seq: u64,
            ident: String,
            rows: Vec<Record>,
            all_baseline: bool,
        }
        let mut cgroups: Vec<CGroup> = Vec::new();
        let mut by_key: std::collections::HashMap<(u64, String), usize> =
            std::collections::HashMap::new();
        let mut identities: Vec<(Option<String>, Option<String>, u64, bool)> = Vec::new();
        let mut foreign: Vec<(String, Option<u64>)> = Vec::new();
        let mut intents = Vec::new();
        let mut interrupt_records = Vec::new();
        let mut presentation_records = std::collections::BTreeMap::new();
        for l in lines_in {
            let r = match l {
                Line::Known(r) => *r,
                Line::Foreign { raw, seq } => {
                    foreign.push((raw, seq));
                    continue;
                }
                Line::Retired { .. } => continue,
            };
            match r {
                Record::Inbox {
                    seq,
                    ref feed_id,
                    ref action_key,
                    event_at,
                    transport,
                    baseline,
                    ref item,
                    ..
                } => {
                    let ident = logical_ident(
                        feed_id.as_deref(),
                        action_key.as_deref(),
                        event_at,
                        transport,
                        item,
                    );
                    let gi = *by_key.entry((seq, ident.clone())).or_insert_with(|| {
                        cgroups.push(CGroup {
                            seq,
                            ident,
                            rows: Vec::new(),
                            all_baseline: true,
                        });
                        cgroups.len() - 1
                    });
                    cgroups[gi].all_baseline &= baseline;
                    cgroups[gi].rows.push(r);
                }
                Record::Obs {
                    feed_id,
                    action_key,
                    at,
                    baseline,
                    ..
                } => {
                    if feed_id.is_some() || action_key.is_some() {
                        identities.push((feed_id, action_key, at, baseline));
                    }
                }
                Record::Ack { .. } => {}
                Record::TimerProgress { .. } => {
                    return Err(std::io::Error::other(
                        "recurrence progress in non-recurring WAL",
                    ));
                }
                Record::ReplyIntent { .. } => intents.push(r),
                Record::Interrupt { .. } => interrupt_records.push(r),
                Record::Presentation { seq, ref ident, .. } => {
                    presentation_records
                        .entry((seq, ident.clone()))
                        .or_insert(r);
                }
                Record::ReplyOperation { .. }
                | Record::MessageReceipt { .. }
                | Record::MessageHistoryPruned { .. }
                | Record::RelayOverflow { .. } => {}
            }
        }
        let covered = |g: &CGroup| {
            acks.iter()
                .any(|(a, i, _)| ack_covers(*a, i.as_deref(), g.seq, &g.ident))
        };
        let handled: Vec<usize> = (0..cgroups.len())
            .filter(|&i| cgroups[i].all_baseline || covered(&cgroups[i]))
            .collect();
        // Presentation split (log-timeline-github-events): the newest
        // DISPLAY_CAP handled GROUPS stay verbatim; older ones fold to
        // the union of their copies' identity observations.
        let fold_older = handled.len().saturating_sub(DISPLAY_CAP);
        let mut retained: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let pending_message_targets: std::collections::BTreeSet<_> =
            message::operations(&message_lines)?
                .into_iter()
                .filter(|s| s.receipt.is_none())
                .map(|s| (s.operation.original_seq, s.operation.original_ident))
                .collect();
        for (rank, &gi) in handled.iter().enumerate() {
            if rank < fold_older
                && !pending_message_targets.contains(&(cgroups[gi].seq, cgroups[gi].ident.clone()))
            {
                for r in &cgroups[gi].rows {
                    if let Record::Inbox {
                        at,
                        feed_id,
                        action_key,
                        ..
                    } = r
                        && (feed_id.is_some() || action_key.is_some())
                    {
                        identities.push((feed_id.clone(), action_key.clone(), *at, false));
                    }
                }
            } else {
                retained.insert(gi);
            }
        }
        let handled_set: std::collections::HashSet<usize> = handled.iter().copied().collect();
        // Kept records: every physical row of unhandled groups and of
        // retained handled groups, in original group order.
        let mut unhandled: Vec<Record> = Vec::new();
        let mut retained_handled: Vec<(Record, String, bool)> = Vec::new();
        for (gi, g) in cgroups.iter().enumerate() {
            if !handled_set.contains(&gi) {
                unhandled.extend(g.rows.iter().cloned());
            } else if retained.contains(&gi) {
                for r in &g.rows {
                    retained_handled.push((r.clone(), g.ident.clone(), g.all_baseline));
                }
            }
        }
        // Ack retention through the SAME matcher: every ack that
        // covers a retained non-baseline handled group survives the
        // rewrite (deduped by selector); acks whose groups folded or
        // never existed are dropped.
        let mut kept_acks: Vec<Record> = Vec::new();
        let mut seen_selectors: std::collections::HashSet<(u64, Option<String>, Option<String>)> =
            std::collections::HashSet::new();
        for (a_seq, a_ident, rec) in &acks {
            let reply_key = match rec {
                Record::Ack {
                    reply: Some(reply), ..
                } => Some(reply.idempotency_key.clone()),
                _ => None,
            };
            if !seen_selectors.insert((*a_seq, a_ident.clone(), reply_key)) {
                continue;
            }
            let needed = cgroups.iter().enumerate().any(|(gi, g)| {
                retained.contains(&gi)
                    && !g.all_baseline
                    && ack_covers(*a_seq, a_ident.as_deref(), g.seq, &g.ident)
            });
            if needed {
                kept_acks.push(rec.clone());
            }
        }
        // Foreign retention: EXACTLY the newest LOG_IDENTITY_CAP
        // lines (codex 777eee9 — no immortal exemptions). Dropping a
        // line drops the identity its seq reservation protected, so
        // the reservation legitimately dies with it: the allocator
        // high-water is whatever the RETAINED lines say on the next
        // load.
        let start = foreign.len().saturating_sub(LOG_IDENTITY_CAP);
        let dropped_foreign = start;
        let kept_foreign: Vec<&(String, Option<u64>)> = foreign[start..].iter().collect();
        // The horizons are INDEPENDENT (codex 66c8579): a run of
        // relay-only action keys must not evict still-relevant feed
        // ids, nor vice versa. Keep the union of the newest
        // LOG_IDENTITY_CAP feed-id bearers and the newest
        // LOG_IDENTITY_CAP action-key bearers, in original order —
        // matching what fold() will reconstruct per horizon.
        let keep = {
            let mut keep = vec![false; identities.len()];
            let mut feed_seen = 0usize;
            let mut key_seen = 0usize;
            for (i, (feed_id, action_key, _, _)) in identities.iter().enumerate().rev() {
                let want_feed = feed_id.is_some() && feed_seen < LOG_IDENTITY_CAP;
                let want_key = action_key.is_some() && key_seen < LOG_IDENTITY_CAP;
                if want_feed || want_key {
                    keep[i] = true;
                    if feed_id.is_some() {
                        feed_seen += 1;
                    }
                    if action_key.is_some() {
                        key_seen += 1;
                    }
                }
            }
            keep
        };
        let mut out = String::new();
        for (i, (feed_id, action_key, at, baseline)) in identities.into_iter().enumerate() {
            if !keep[i] {
                continue;
            }
            let rec = Record::Obs {
                v: CURRENT_V,
                at,
                feed_id,
                action_key,
                baseline,
            };
            out.push_str(&serde_json::to_string(&rec).map_err(std::io::Error::other)?);
            out.push('\n');
        }
        let mut kept_lines = out.lines().count();
        for rec in &unhandled {
            out.push_str(&serde_json::to_string(rec).map_err(std::io::Error::other)?);
            out.push('\n');
            kept_lines += 1;
        }
        for (rec, _, _) in &retained_handled {
            out.push_str(&serde_json::to_string(rec).map_err(std::io::Error::other)?);
            out.push('\n');
            kept_lines += 1;
        }
        for ack in &kept_acks {
            out.push_str(&serde_json::to_string(ack).map_err(std::io::Error::other)?);
            out.push('\n');
            kept_lines += 1;
        }
        let targets: std::collections::BTreeSet<_> = cgroups
            .iter()
            .enumerate()
            .filter(|(i, _)| !handled_set.contains(i) || retained.contains(i))
            .map(|(_, g)| (g.seq, g.ident.clone()))
            .collect();
        for (key, record) in presentation_records {
            if targets.contains(&key) {
                out.push_str(&serde_json::to_string(&record).map_err(std::io::Error::other)?);
                out.push('\n');
                kept_lines += 1;
            }
        }
        for record in message::compact_records(&message_lines, &targets)? {
            out.push_str(&serde_json::to_string(&record).map_err(std::io::Error::other)?);
            out.push('\n');
            kept_lines += 1;
        }
        for intent in intents {
            if let Record::ReplyIntent { seq, ref ident, .. } = intent
                && cgroups
                    .iter()
                    .enumerate()
                    .any(|(gi, g)| !handled_set.contains(&gi) && g.seq == seq && &g.ident == ident)
            {
                out.push_str(&serde_json::to_string(&intent).map_err(std::io::Error::other)?);
                out.push('\n');
                kept_lines += 1;
            }
        }
        for record in interrupt_records {
            if let Record::Interrupt { seq, ref ident, .. } = record
                && cgroups.iter().enumerate().any(|(gi, group)| {
                    (!handled_set.contains(&gi) || retained.contains(&gi))
                        && group.seq == seq
                        && &group.ident == ident
                })
            {
                out.push_str(&serde_json::to_string(&record).map_err(std::io::Error::other)?);
                out.push('\n');
                kept_lines += 1;
            }
        }
        for (raw, _) in kept_foreign {
            out.push_str(raw);
            out.push('\n');
            kept_lines += 1;
        }
        self.rewrite_compacted_unlocked(out.as_bytes(), kept_lines)?;
        Ok(dropped_foreign)
    }

    /// Caller holds the exclusive sidecar lock. Both ordinary history and
    /// recurring progress use this one crash-safe WAL replacement boundary.
    fn rewrite_compacted_unlocked(&mut self, bytes: &[u8], lines: usize) -> std::io::Result<()> {
        let _permit = self.permit()?;
        let tmp = self.log_path.with_extension("jsonl.tmp");
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        self.sync_durable_file(&file)?;
        std::fs::rename(&tmp, &self.log_path)?;
        self.sync_durable_directory()?;
        self.lines = lines;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn reply_required_messages_use_a_specific_v2_record_and_survive_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = EventLog::open(dir.path(), "messages").unwrap();
        let old: WaitItem = serde_json::from_value(
            serde_json::json!({"kind":"message", "handle":"old", "subject":"hello", "body":"hello"}),
        )
        .unwrap();
        assert!(!old.event_view().unwrap().requires_reply);
        log.append_inbox(Transport::Message, None, Some("old"), None, &old)
            .unwrap();
        let mut required = old.clone();
        if let WaitItem::Message {
            handle,
            requires_reply,
            reply_route,
            ..
        } = &mut required
        {
            *handle = "new".into();
            *requires_reply = true;
            *reply_route = Some(clank_core::wait::MessageReplyRoute {
                repo: dir.path().into(),
                agent: clank_core::ids::AgentLabel::parse("alpha").unwrap(),
            });
        }
        log.append_inbox(Transport::Message, None, Some("new"), None, &required)
            .unwrap();
        let text = std::fs::read_to_string(dir.path().join("messages.jsonl")).unwrap();
        let raw: Vec<serde_json::Value> = text
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(raw[0]["v"], 1);
        assert!(raw[0]["item"].get("requires_reply").is_none());
        assert_eq!(raw[1]["v"], 2);
        // This is the prior reader's version gate: even after ignoring new
        // payload fields, it cannot expose the v2 obligation as plain work.
        let record: Record = serde_json::from_value(raw[1].clone()).unwrap();
        assert!(record.version() > CURRENT_V);
        assert!(record.understood());
        let mut future = raw[1].clone();
        future["v"] = serde_json::json!(3);
        let mut unrelated = raw[0].clone();
        unrelated["v"] = serde_json::json!(2);
        for foreign in [future, unrelated] {
            assert!(matches!(
                &EventLog::parse(&format!("{foreign}\n")).unwrap()[0],
                Line::Foreign { .. }
            ));
        }
        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let mut restarted = EventLog::open(dir.path(), "messages").unwrap();
        let rows = restarted.read_rows().unwrap().unwrap().rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].item, required);
        restarted
            .append_checked_ack(rows[0].seq, &rows[0].ident)
            .unwrap();
        assert!(
            restarted
                .append_checked_ack(rows[1].seq, &rows[1].ident)
                .is_err()
        );
        if let WaitItem::Message { reply_route, .. } = &mut required {
            *reply_route = None;
        }
        assert!(
            restarted
                .append_inbox(Transport::Message, None, None, None, &required)
                .is_err()
        );
    }

    use super::*;

    /// A follower reading its log is not a change to it; a failed watch
    /// and a stopped one are failures the follower is told of, not
    /// wakes and not silence.
    #[tokio::test]
    async fn a_followers_log_watch_ignores_reads_and_reports_failure() {
        use crate::fs_notice::tests::{event, opened};
        let log = std::path::Path::new("/events/src.jsonl");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut handle = log_handler(tx);
        handle(opened(log));
        assert!(rx.try_recv().is_err(), "its own read woke it");
        handle(event(
            notify::EventKind::Create(notify::event::CreateKind::File),
            log,
        ));
        assert_eq!(next_change(&mut rx).await, Ok(()));
        handle(Err(notify::Error::generic("the stream died")));
        assert_eq!(
            next_change(&mut rx).await,
            Err("the stream died".to_string())
        );
        drop(handle);
        let stopped =
            tokio::time::timeout(std::time::Duration::from_secs(5), next_change(&mut rx)).await;
        assert!(
            matches!(stopped, Ok(Err(_))),
            "a stopped watcher is a failure, not silence: {stopped:?}"
        );
    }

    /// A holder appends rows to the log a follower watches, in place:
    /// the append is a change, and a new log beside it is one too.
    #[tokio::test]
    async fn an_append_to_a_followed_log_is_a_change() {
        async fn heard(changes: &mut LogChanges) -> bool {
            tokio::time::timeout(std::time::Duration::from_secs(5), changes.changed())
                .await
                .is_ok_and(|changed| changed.is_ok())
        }
        let dir = tempfile::tempdir().unwrap();
        let events = dunce::canonicalize(dir.path()).unwrap();
        let log = events.join("src.jsonl");
        std::fs::write(&log, "{}\n").unwrap();
        let mut changes = LogChanges::watch(&events).unwrap();
        {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
            file.write_all(b"{}\n").unwrap();
        }
        assert!(heard(&mut changes).await, "an appended row was not heard");
        std::fs::write(events.join("other.jsonl"), "").unwrap();
        assert!(heard(&mut changes).await, "a new log was not heard");
    }

    fn item(n: u64) -> WaitItem {
        WaitItem::GithubEvent {
            presentation: None,
            repo: "o/r".into(),
            event: "pr_comment".into(),
            detail: Some("review_comment".into()),
            number: Some(n),
            title: Some(format!("t{n}")),
            actor: Some("alice".into()),
            url: Some(format!("https://x/{n}")),
            instructions: None,
            content: None,
        }
    }

    fn reply_fixture() -> EventReply {
        EventReply {
            id: "question/雪".into(),
            text: "  answer\n".into(),
            author: "alpha".into(),
            idempotency_key: "stable-key".into(),
            route: clank_core::wait::CommandReplyRoute {
                command: vec!["backend".into(), "--answer".into()],
                cwd: PathBuf::from("/original/cwd"),
                state_dir: Some(PathBuf::from("/original/state")),
            },
        }
    }

    /// A deliberate reply to a command event lives in that source's own WAL:
    /// pending, it survives compaction and restart and holds its parent;
    /// it must name the parent's saved route, and never acknowledges.
    #[test]
    fn a_command_reply_operation_is_durable_in_its_source_wal() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = EventLog::open(dir.path(), "command-questions-0000").unwrap();
        let route = reply_fixture().route;
        let event = WaitItem::CommandEvent {
            presentation: None,
            source_cwd: None,
            name: "questions".into(),
            id: "question/雪".into(),
            event: "questions".into(),
            content: "Which?".into(),
            at: None,
            failure: false,
            requires_reply: false,
            reply_route: Some(route.clone()),
            selector: None,
        };
        let seq = log
            .append_inbox(Transport::Command, Some("q"), None, None, &event)
            .unwrap();
        let ident = log.read_rows().unwrap().unwrap().rows[0].ident.clone();
        let op = ReplyOperation {
            id: "op-1".into(),
            repo: dir.path().into(),
            author: clank_core::ids::AgentLabel::parse("alpha").unwrap(),
            original_seq: seq,
            original_ident: ident,
            original_handle: "question/雪".into(),
            route: ReplyRoute::Command(route.clone()),
            text: "progress".into(),
            at: 7,
            acknowledge: false,
            source_name: Some("questions".into()),
        };
        let mut moved = route.clone();
        moved.cwd = PathBuf::from("/elsewhere");
        for refused in [
            ReplyOperation {
                route: ReplyRoute::Command(moved),
                ..op.clone()
            },
            ReplyOperation {
                acknowledge: true,
                ..op.clone()
            },
            ReplyOperation {
                route: ReplyRoute::Message(clank_core::wait::MessageReplyRoute {
                    repo: dir.path().into(),
                    agent: clank_core::ids::AgentLabel::parse("beta").unwrap(),
                }),
                ..op.clone()
            },
        ] {
            assert!(log.begin_reply_operation(&refused).is_err(), "{refused:?}");
        }
        let state = log.begin_reply_operation(&op).unwrap();
        log.append_ack(seq).unwrap();
        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let mut restarted = EventLog::open(dir.path(), "command-questions-0000").unwrap();
        assert!(
            restarted.load().unhandled.is_empty(),
            "a reply holds no work"
        );
        let row = restarted.read_rows().unwrap().unwrap().rows.remove(0);
        assert_eq!(row.replies.len(), 1);
        assert_eq!(row.replies[0].operation, op);
        assert!(row.replies[0].receipt.is_none());
        assert_eq!(restarted.begin_reply_operation(&op).unwrap(), state);
        let accepted = Acceptance::Command { accepted_at: 9 };
        restarted.accept_reply_operation(&state, &accepted).unwrap();
        restarted
            .accept_reply_operation(&state, &Acceptance::Command { accepted_at: 10 })
            .unwrap();
        assert_eq!(
            restarted.reply_operations().unwrap()[0].receipt,
            Some(accepted)
        );
    }

    #[test]
    fn pending_and_accepted_replies_survive_compaction_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = log_in(dir.path());
        let seq = log
            .append_inbox(Transport::Poll, Some("question"), None, None, &item(1))
            .unwrap();
        let ident = log.read_rows().unwrap().unwrap().rows[0].ident.clone();
        let reply = reply_fixture();
        assert!(log.append_reply_intent(seq, &ident, &reply).unwrap());
        assert!(!log.append_reply_intent(seq, &ident, &reply).unwrap());
        let mut conflicting = reply.clone();
        conflicting.text = "different".into();
        assert!(log.append_reply_intent(seq, &ident, &conflicting).is_err());
        assert!(log.accept_reply(seq, &ident, &conflicting).is_err());
        assert!(log.append_checked_ack(seq, &ident).is_err());
        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let mut restarted = log_in(dir.path());
        assert_eq!(restarted.load().unhandled.len(), 1);
        let pending = restarted.read_rows().unwrap().unwrap().rows.remove(0);
        assert_eq!(pending.reply.as_ref(), Some(&reply));
        assert!(!pending.acked && !pending.reply_accepted);
        assert!(restarted.accept_reply(seq, &ident, &reply).unwrap());
        assert!(!restarted.accept_reply(seq, &ident, &reply).unwrap());
        restarted.lines = COMPACT_AT;
        restarted.maybe_compact().unwrap();
        let mut restarted = log_in(dir.path());
        assert!(restarted.load().unhandled.is_empty());
        let accepted = restarted.read_rows().unwrap().unwrap().rows.remove(0);
        assert!(accepted.acked && accepted.reply_accepted);
        assert_eq!(accepted.reply.as_ref(), Some(&reply));
        let text = std::fs::read_to_string(&restarted.log_path).unwrap();
        assert!(
            text.lines().any(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value["t"] == "ack" && value["reply"]["text"] == reply.text
            }),
            "acceptance and retirement must be the same record"
        );
    }

    #[test]
    fn reply_acceptance_repairs_a_crash_torn_tail_without_losing_owed_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = log_in(dir.path());
        let seq = log
            .append_inbox(Transport::Poll, Some("question"), None, None, &item(1))
            .unwrap();
        let ident = log.read_rows().unwrap().unwrap().rows[0].ident.clone();
        let reply = reply_fixture();
        log.append_reply_intent(seq, &ident, &reply).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&log.log_path)
            .unwrap();
        file.write_all(br#"{"t":"ack","v":1,"seq":1,"reply":{"text":"ans"#)
            .unwrap();
        file.sync_data().unwrap();
        drop(file);
        let mut restarted = log_in(dir.path());
        assert_eq!(restarted.load().unhandled.len(), 1);
        assert_eq!(
            restarted.read_rows().unwrap().unwrap().rows[0]
                .reply
                .as_ref(),
            Some(&reply)
        );
        restarted.accept_reply(seq, &ident, &reply).unwrap();
        let mut restarted = log_in(dir.path());
        let loaded = restarted.load();
        assert!(!loaded.log_quarantined);
        assert!(loaded.unhandled.is_empty());
        assert!(restarted.read_rows().unwrap().unwrap().rows[0].reply_accepted);
    }

    #[test]
    fn retrying_a_visible_intent_repairs_its_missing_newline_before_other_ingestion() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = log_in(dir.path());
        let seq = log
            .append_inbox(Transport::Poll, Some("question"), None, None, &item(1))
            .unwrap();
        let ident = log.read_rows().unwrap().unwrap().rows[0].ident.clone();
        let reply = reply_fixture();
        log.append_reply_intent(seq, &ident, &reply).unwrap();
        // The intent is valid JSON, but its newline did not reach storage.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&log.log_path)
            .unwrap();
        file.set_len(file.metadata().unwrap().len() - 1).unwrap();
        file.sync_data().unwrap();
        drop(file);
        let mut restarted = log_in(dir.path());
        restarted.load();
        assert!(!restarted.append_reply_intent(seq, &ident, &reply).unwrap());
        restarted
            .append_inbox(Transport::Poll, Some("unrelated"), None, None, &item(2))
            .unwrap();
        let read = restarted
            .read_rows()
            .unwrap()
            .expect("retry must restore framing for the producer");
        assert_eq!(read.rows.len(), 2);
        assert_eq!(read.rows[0].reply.as_ref(), Some(&reply));
        assert!(!read.rows[0].acked);
        restarted.accept_reply(seq, &ident, &reply).unwrap();
        assert!(restarted.read_rows().unwrap().unwrap().rows[0].reply_accepted);
    }

    #[test]
    fn a_reused_sequence_cannot_substitute_a_different_event_during_reply_or_plain_ack() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = log_in(dir.path());
        let seq = log
            .append_inbox(Transport::Poll, Some("first"), None, None, &item(1))
            .unwrap();
        let ident = log.read_rows().unwrap().unwrap().rows[0].ident.clone();
        let reply = reply_fixture();
        log.append_reply_intent(seq, &ident, &reply).unwrap();
        // Replace the WAL with another event at the same display sequence.
        std::fs::remove_file(&log.log_path).unwrap();
        let mut replacement = log_in(dir.path());
        assert_eq!(
            replacement
                .append_inbox(Transport::Poll, Some("replacement"), None, None, &item(2))
                .unwrap(),
            seq
        );
        let before = std::fs::read(&replacement.log_path).unwrap();
        assert!(log.accept_reply(seq, &ident, &reply).is_err());
        assert!(log.append_reply_intent(seq, &ident, &reply).is_err());
        assert!(log.append_checked_ack(seq, &ident).is_err());
        assert_eq!(std::fs::read(&replacement.log_path).unwrap(), before);
        assert!(!replacement.read_rows().unwrap().unwrap().rows[0].acked);
    }

    /// The WAL says whether a write LANDED, which is the one thing a
    /// reader presenting from the log cannot work out for itself.
    ///
    /// The failure half matters most: github warns once and keeps
    /// DELIVERING, so the agent still learns about an event whose
    /// append failed — and a reader told that was durable would
    /// present from a log that has no row for it, which is the event
    /// lost (codex on aa3d9a5).
    #[test]
    fn a_write_that_did_not_land_is_reported_as_transient() {
        use crate::cli::event_source::Durability;

        let dir = tempfile::tempdir().unwrap();
        let wal = SharedWal::new(Some(log_in(dir.path())));
        assert_eq!(
            wal.durability_of_a_write(&item(1)),
            Durability::Logged,
            "an ordinary append is in the log"
        );

        // A DIRECTORY where the log's file belongs: the append cannot
        // land, and the existing behaviour is to warn once and carry
        // on rather than to stop delivering.
        let blocked = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(blocked.path().join("github-o-r-abcd.jsonl")).unwrap();
        let wal = SharedWal::new(Some(log_in(blocked.path())));
        assert_eq!(wal.durability_of_a_write(&item(2)), Durability::Transient);
        assert_eq!(
            wal.durability_of_a_write(&item(3)),
            Durability::Transient,
            "and it keeps saying so after the one warning"
        );

        // No log at all: nothing will ever hold it either.
        assert_eq!(
            SharedWal::disabled().durability_of_a_write(&item(4)),
            Durability::Transient
        );
    }

    fn log_in(dir: &Path) -> EventLog {
        EventLog::open(dir, "github-o-r-abcd").unwrap()
    }

    /// A process that has seen a newer clank installed changes no log:
    /// no row, no durable record, no compaction. Under the permit of work
    /// it had in flight before it saw that, each still goes through: what
    /// it already delivered is still recorded.
    #[test]
    fn a_stale_process_writes_a_log_only_under_a_permit_it_already_held() {
        let installed = crate::upgrade::tests::Installed::current();
        let authority = installed.authority();
        let dir = tempfile::tempdir().unwrap();
        let mut log = log_in(dir.path()).guarded_by(authority.clone());
        let seq = log
            .append_inbox(Transport::Poll, Some("a"), None, None, &item(1))
            .expect("current");
        let shown = log.presentation_key(seq, Transport::Poll, Some("a"), None, None, &item(1));
        let in_flight = authority.permit().expect("current");
        installed.replace(1);

        let file = dir.path().join("github-o-r-abcd.jsonl");
        let before = std::fs::read(&file).unwrap();
        let each = |log: &mut EventLog| {
            log.load();
            let row = log
                .append_inbox(Transport::Poll, Some("b"), None, None, &item(2))
                .map(drop);
            let record = log
                .append_presentations(std::slice::from_ref(&shown), 100, || true)
                .map(drop);
            log.lines = COMPACT_AT;
            let compaction = log.maybe_compact().map(drop);
            [row, record, compaction]
        };

        let mut fresh = log_in(dir.path()).guarded_by(authority.clone());
        for refused in each(&mut fresh) {
            let why = refused.expect_err("a stale process wrote").to_string();
            assert!(why.contains("no longer writes"), "{why}");
        }
        assert_eq!(std::fs::read(&file).unwrap(), before);

        let mut settling = log_in(dir.path())
            .guarded_by(authority.clone())
            .under(&in_flight);
        for written in each(&mut settling) {
            written.expect("written under the permit held");
        }
        assert_ne!(std::fs::read(&file).unwrap(), before);
    }

    /// Rows the retired PR-review draft watch wrote, copied VERBATIM
    /// from a real `draft-pr-587-run-1790686177382821000.jsonl`: two
    /// changes, then their acks.
    pub(crate) const RETIRED_DRAFT_JSONL: &str = concat!(
        r#"{"t":"inbox","v":1,"seq":1,"at":1790686451,"transport":"draft","action_key":"draft:587:1790686177382821000:claude:1","item":{"kind":"draft_changed","pr":587,"instance":1790686177382821000,"comment":4133674383,"path":"frostsnapp/lib/psbt.dart","change":"added","revision":1}}"#,
        "\n",
        r#"{"t":"inbox","v":1,"seq":2,"at":1790686451,"transport":"draft","action_key":"draft:587:1790686177382821000:claude:2","item":{"kind":"draft_changed","pr":587,"instance":1790686177382821000,"comment":4133674734,"path":"frostsnapp/rust/src/api/bitcoin.rs","change":"added","revision":2}}"#,
        "\n",
        r#"{"t":"ack","v":1,"seq":1,"at":1790686470}"#,
        "\n",
        r#"{"t":"ack","v":1,"seq":2,"at":1790686470}"#,
        "\n",
    );

    /// A log holding a retired variant's rows still loads, takes new
    /// events, acks and compacts them, and keeps the old bytes.
    ///
    /// The draft rows name a transport and an item kind this build no
    /// longer has. Read as corruption, the log would be quarantined
    /// and its custody lost; read as live, they could be handed out
    /// again. Foreign is neither.
    #[test]
    fn retired_draft_rows_stay_foreign_through_ack_compaction_and_reload() {
        let dir = tempdir();
        let key = "draft-pr-587-run-1790686177382821000";
        std::fs::write(dir.join(format!("{key}.jsonl")), RETIRED_DRAFT_JSONL).unwrap();
        let mut log = EventLog::open(&dir, key).unwrap();
        let loaded = log.load();
        assert!(!loaded.log_quarantined, "foreign, not corrupt");
        assert_eq!(loaded.foreign, 2);
        assert!(loaded.unhandled.is_empty(), "{:?}", loaded.unhandled);

        let seq = log
            .append_inbox(Transport::Poll, Some("live"), None, None, &item(1))
            .unwrap();
        assert!(seq > 2, "the retired rows keep their seqs reserved: {seq}");
        let read = log.read_rows().unwrap().expect("foreign, not corrupt");
        assert_eq!(read.foreign, 2);
        assert_eq!(read.rows.len(), 1, "{:?}", read.rows);
        assert_eq!(read.rows[0].seq, seq);
        log.append_checked_ack(seq, &read.rows[0].ident).unwrap();

        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let text = std::fs::read_to_string(dir.join(format!("{key}.jsonl"))).unwrap();
        for retired in RETIRED_DRAFT_JSONL
            .lines()
            .filter(|l| l.contains(r#""t":"inbox""#))
        {
            assert!(text.contains(retired), "kept byte-verbatim: {text}");
        }

        let mut restarted = EventLog::open(&dir, key).unwrap();
        let reloaded = restarted.load();
        assert!(!reloaded.log_quarantined);
        assert_eq!(reloaded.foreign, 2);
        assert!(reloaded.unhandled.is_empty(), "{:?}", reloaded.unhandled);
        let read = restarted.read_rows().unwrap().unwrap();
        assert!(
            read.rows.iter().all(|r| r.seq == seq && r.acked),
            "{:?}",
            read.rows
        );
        let next = restarted
            .append_inbox(Transport::Poll, Some("later"), None, None, &item(2))
            .unwrap();
        assert!(next > seq, "{next} after {seq}");
    }

    /// Frozen bytes (durable-formats-survive-upgrade): two v1 messages,
    /// the first acked; a v2 message that requires a reply; a record from
    /// a newer clank; and a final line a crash tore.
    const FROZEN_MESSAGES: &str =
        include_str!("../../../tests/fixtures/formats/events-messages.jsonl");

    fn owed(log: &mut EventLog) -> (Vec<String>, Vec<(u64, bool)>, Vec<u64>) {
        let loaded = log.load();
        assert!(!loaded.log_quarantined, "foreign and torn, not corrupt");
        assert_eq!(loaded.foreign, 1);
        let mut keys = loaded.action_keys;
        keys.sort();
        let read = log.read_rows().unwrap().expect("readable");
        let acks = read.rows.iter().map(|r| (r.seq, r.acked)).collect();
        let replies = read
            .rows
            .iter()
            .filter(|r| {
                matches!(
                    &r.item,
                    WaitItem::Message {
                        requires_reply: true,
                        reply_route: Some(route),
                        ..
                    } if route.agent.as_str() == "coordinator"
                )
            })
            .map(|r| r.seq)
            .collect();
        (keys, acks, replies)
    }

    #[test]
    fn a_frozen_message_log_keeps_its_keys_acks_obligation_and_foreign_record() {
        let dir = tempdir();
        std::fs::write(dir.join("messages.jsonl"), FROZEN_MESSAGES).unwrap();
        let mut log = EventLog::open(&dir, "messages").unwrap();
        let before = owed(&mut log);
        assert_eq!(
            before,
            (
                vec![
                    "message#claude/00000000000000000000aa01".to_string(),
                    "message#codex/00000000000000000000aa02".to_string(),
                    "message#coordinator/00000000000000000000aa03".to_string(),
                ],
                vec![(1, true), (2, false), (3, false)],
                vec![3],
            )
        );
        let unhandled: Vec<u64> = log.load().unhandled.iter().map(|e| e.seq).collect();
        assert_eq!(unhandled, [2, 3]);

        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let text = std::fs::read_to_string(dir.join("messages.jsonl")).unwrap();
        assert!(
            !text.contains("\"transp\n") && !text.ends_with("\"transp"),
            "compaction rewrote the log without its torn tail: {text}"
        );
        let foreign = FROZEN_MESSAGES
            .lines()
            .find(|l| l.contains("a_record_from_a_newer_clank"))
            .unwrap();
        assert!(text.contains(foreign), "kept byte-verbatim: {text}");

        let mut restarted = EventLog::open(&dir, "messages").unwrap();
        assert_eq!(owed(&mut restarted), before);
        let next = restarted
            .append_inbox(Transport::Poll, Some("later"), None, None, &item(1))
            .unwrap();
        assert!(next > 4, "the foreign record keeps seq 4 reserved: {next}");
    }

    /// Frozen bytes: `run_ended` rows an older clank logged between two
    /// messages, acked by identity, by bare sequence and not at all, the
    /// last of them the log's highest sequence.
    const FROZEN_RUN_ENDS: &str =
        include_str!("../../../tests/fixtures/formats/events-run-ended.jsonl");

    fn unhandled_seqs(log: &mut EventLog) -> Vec<u64> {
        let loaded = log.load();
        assert!(!loaded.log_quarantined, "a retired kind is not corruption");
        assert_eq!(loaded.foreign, 0, "nor another clank's record");
        loaded.unhandled.iter().map(|e| e.seq).collect()
    }

    /// A retired row is owed nothing and shown nowhere, but its sequence
    /// stays reserved, so the next message is numbered past it, until
    /// compaction drops it.
    #[test]
    fn a_retired_run_end_is_never_owed_and_keeps_its_seq_until_compacted() {
        let dir = tempdir();
        std::fs::write(dir.join("messages.jsonl"), FROZEN_RUN_ENDS).unwrap();
        let mut log = EventLog::open(&dir, "messages").unwrap();
        assert_eq!(unhandled_seqs(&mut log), [1, 4]);
        let read = log.read_rows().unwrap().expect("readable");
        assert_eq!(read.foreign, 0);
        assert_eq!(read.rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 4]);
        let next = log
            .append_inbox(
                Transport::Message,
                None,
                Some("message#claude/new"),
                None,
                &item(1),
            )
            .unwrap();
        assert_eq!(next, 7, "past every retired row");
        assert_eq!(unhandled_seqs(&mut log), [1, 4, 7]);

        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let text = std::fs::read_to_string(dir.join("messages.jsonl")).unwrap();
        assert!(
            !text.contains("run_ended") && !text.contains("run-ended#"),
            "{text}"
        );
        let mut restarted = EventLog::open(&dir, "messages").unwrap();
        assert_eq!(unhandled_seqs(&mut restarted), [1, 4, 7]);
    }

    /// A bare ack of a retired row's sequence covers no later event:
    /// compaction drops the ack with the row, so a sequence reused after
    /// it is a new event's own.
    #[test]
    fn a_stale_ack_of_a_retired_seq_never_covers_a_new_event() {
        let dir = tempdir();
        let mut lines = FROZEN_RUN_ENDS.lines();
        let message = lines.next().unwrap();
        let run_end = lines.next().unwrap();
        std::fs::write(
            dir.join("messages.jsonl"),
            format!(
                "{message}\n{run_end}\n{{\"t\":\"ack\",\"v\":1,\"seq\":2,\"at\":1794302000}}\n"
            ),
        )
        .unwrap();
        let mut log = EventLog::open(&dir, "messages").unwrap();
        assert_eq!(unhandled_seqs(&mut log), [1]);
        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let mut restarted = EventLog::open(&dir, "messages").unwrap();
        assert_eq!(unhandled_seqs(&mut restarted), [1]);
        let next = restarted
            .append_inbox(
                Transport::Message,
                None,
                Some("message#claude/new"),
                None,
                &item(1),
            )
            .unwrap();
        assert_eq!(unhandled_seqs(&mut restarted), [1, next]);
    }

    #[test]
    fn roundtrip_unhandled_cursor_and_keys() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        assert!(!log.load().warm, "no file yet = cold start");
        log.append_observation(Some("100"), None, false).unwrap();
        let s1 = log
            .append_inbox(
                Transport::Poll,
                Some("101"),
                Some("review#1"),
                None,
                &item(1),
            )
            .unwrap();
        let s2 = log
            .append_inbox(Transport::Relay, None, Some("review#2"), None, &item(2))
            .unwrap();
        assert_ne!(s1, s2);
        let mut fresh = log_in(&dir);
        let loaded = fresh.load();
        assert!(loaded.warm);
        assert_eq!(
            loaded.unhandled.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![s1, s2]
        );
        assert_eq!(loaded.unhandled[0].item, item(1), "byte-faithful payload");
        assert_eq!(loaded.feed_ids, vec!["100".to_string(), "101".into()]);
        assert_eq!(
            loaded.action_keys,
            vec!["review#1".to_string(), "review#2".into()]
        );
    }

    #[test]
    fn reply_requirements_survive_compaction_and_old_rows_default_to_plain_ack() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        let legacy = serde_json::json!({
            "kind": "command_event", "name": "questions", "id": "old",
            "event": "question", "content": "Which option?"
        });
        let ordinary: WaitItem = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!ordinary.event_view().unwrap().requires_reply);
        assert!(
            serde_json::to_value(&ordinary)
                .unwrap()
                .get("requires_reply")
                .is_none()
        );
        let mut required_wire = legacy;
        required_wire["id"] = "new".into();
        required_wire["requires_reply"] = true.into();
        let required: WaitItem = serde_json::from_value(required_wire).unwrap();
        log.append_inbox(Transport::Command, Some("old"), None, None, &ordinary)
            .unwrap();
        log.append_inbox(Transport::Command, Some("new"), None, None, &required)
            .unwrap();
        // Force the real rewrite without thousands of unrelated fixture rows.
        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let mut fresh = log_in(&dir);
        let loaded = fresh.load();
        assert_eq!(loaded.unhandled.len(), 2);
        assert!(
            !loaded.unhandled[0]
                .item
                .event_view()
                .unwrap()
                .requires_reply
        );
        assert!(
            loaded.unhandled[1]
                .item
                .event_view()
                .unwrap()
                .requires_reply
        );
    }

    #[test]
    fn ack_flips_unhandled_and_unknown_ack_is_inert() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        let s1 = log
            .append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .unwrap();
        log.append_inbox(Transport::Poll, Some("2"), None, None, &item(2))
            .unwrap();
        log.append_ack(s1).unwrap();
        log.append_ack(999).unwrap();
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.unhandled.len(), 1);
        assert_eq!(loaded.unhandled[0].item, item(2));
        // Identities of acked entries remain in the cursor.
        assert_eq!(loaded.feed_ids, vec!["1".to_string(), "2".into()]);
    }

    #[test]
    fn seq_resumes_after_load() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        let s1 = log
            .append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .unwrap();
        let mut fresh = log_in(&dir);
        fresh.load();
        let s2 = fresh
            .append_inbox(Transport::Poll, Some("2"), None, None, &item(2))
            .unwrap();
        assert!(s2 > s1, "seq must not collide across restarts");
    }

    #[test]
    fn baseline_observations_seed_cursor_without_presenting() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        for id in ["10", "11", "12"] {
            log.append_observation(Some(id), None, true).unwrap();
        }
        let loaded = log_in(&dir).load();
        assert!(loaded.warm);
        assert!(loaded.unhandled.is_empty());
        assert_eq!(loaded.feed_ids.len(), 3);
    }

    #[test]
    fn torn_final_line_is_dropped_not_corrupt() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .unwrap();
        let path = dir.join("github-o-r-abcd.jsonl");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("{\"t\":\"inbox\",\"seq\":2,\"at\":9,\"transp"); // torn write
        std::fs::write(&path, text).unwrap();
        let loaded = log_in(&dir).load();
        assert!(loaded.warm, "torn tail is a crash artifact, not corruption");
        assert!(!loaded.log_quarantined);
        assert_eq!(loaded.unhandled.len(), 1);
    }

    #[test]
    fn interior_corruption_quarantines_the_log() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .unwrap();
        let path = dir.join("github-o-r-abcd.jsonl");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text = format!("not json at all\n{text}");
        std::fs::write(&path, text).unwrap();
        let loaded = log_in(&dir).load();
        assert!(loaded.log_quarantined);
        assert!(!loaded.warm, "quarantine degrades to baseline");
        assert!(loaded.unhandled.is_empty());
        assert!(dir.join("github-o-r-abcd.jsonl.corrupt").exists());
        assert!(!path.exists(), "quarantined file moved aside");
    }

    #[test]
    fn corrupt_state_json_keeps_wal_authoritative() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .unwrap();
        log.save_state(Some("etag-x"), Some(60), true).unwrap();
        std::fs::write(dir.join("github-o-r-abcd.state.json"), b"{broken").unwrap();
        let loaded = log_in(&dir).load();
        assert!(loaded.state_corrupt, "cache corruption is reported…");
        assert!(loaded.etag.is_none() && loaded.poll_interval_floor.is_none());
        assert!(loaded.warm, "…but the WAL stays authoritative");
        assert_eq!(loaded.unhandled.len(), 1);
        assert_eq!(loaded.feed_ids, vec!["1".to_string()]);
    }

    #[test]
    fn state_roundtrip() {
        let dir = tempdir();
        let log = log_in(&dir);
        log.save_state(Some("W/\"abc\""), Some(90), true).unwrap();
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.etag.as_deref(), Some("W/\"abc\""));
        assert_eq!(loaded.poll_interval_floor, Some(90));
        assert!(!loaded.state_corrupt);
    }

    #[test]
    fn compaction_preserves_unhandled_and_newest_identities() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        let keep = log
            .append_inbox(
                Transport::Poll,
                Some("keep-me"),
                Some("k#1"),
                None,
                &item(7),
            )
            .unwrap();
        for i in 0..COMPACT_AT {
            let id = format!("{i}");
            let seq = log
                .append_inbox(Transport::Poll, Some(&id), None, None, &item(1))
                .unwrap();
            log.append_ack(seq).unwrap();
        }
        log.maybe_compact().unwrap();
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.unhandled.len(), 1, "old unhandled survives any age");
        assert_eq!(loaded.unhandled[0].seq, keep);
        assert_eq!(loaded.unhandled[0].item, item(7));
        assert_eq!(loaded.feed_ids.len(), LOG_IDENTITY_CAP);
        let has = |id: &str| loaded.feed_ids.iter().any(|x| x == id);
        assert!(
            has(&format!("{}", COMPACT_AT - 1)) && has("keep-me"),
            "newest identities and unhandled identities survive"
        );
        assert!(!has("0"), "oldest identities are dropped");
        // The file physically shrank.
        let lines = std::fs::read_to_string(dir.join("github-o-r-abcd.jsonl"))
            .unwrap()
            .lines()
            .count();
        // Bound = identity horizon + DISPLAY_CAP retained handled
        // pairs (inbox + ack) + the unhandled row.
        assert!(
            lines <= LOG_IDENTITY_CAP + 2 * DISPLAY_CAP + 1,
            "compacted to bound, got {lines}"
        );
    }

    #[test]
    fn compaction_keeps_each_horizon_independently() {
        // codex 66c8579: a flood of newer relay-only action keys must
        // not evict the (few, older) feed ids — the horizons are
        // independent.
        let dir = tempdir();
        let mut log = log_in(&dir);
        for i in 0..5 {
            let id = format!("poll{i}");
            let seq = log
                .append_inbox(Transport::Poll, Some(&id), None, None, &item(1))
                .unwrap();
            log.append_ack(seq).unwrap();
        }
        for i in 0..COMPACT_AT {
            let key = format!("relay#{i}");
            let seq = log
                .append_inbox(Transport::Relay, None, Some(&key), None, &item(1))
                .unwrap();
            log.append_ack(seq).unwrap();
        }
        log.maybe_compact().unwrap();
        let loaded = log_in(&dir).load();
        for i in 0..5 {
            let id = format!("poll{i}");
            assert!(
                loaded.feed_ids.contains(&id),
                "feed id {id} evicted by newer relay-only keys"
            );
        }
        assert_eq!(loaded.action_keys.len(), LOG_IDENTITY_CAP);
        assert!(
            loaded
                .action_keys
                .contains(&format!("relay#{}", COMPACT_AT - 1)),
            "newest action keys kept"
        );
    }

    #[test]
    fn append_during_compaction_loses_nothing() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        for i in 0..COMPACT_AT {
            let id = format!("pre{i}");
            let seq = log
                .append_inbox(Transport::Poll, Some(&id), None, None, &item(1))
                .unwrap();
            log.append_ack(seq).unwrap();
        }
        let dir2 = dir.clone();
        let appender = std::thread::spawn(move || {
            let mut log = log_in(&dir2);
            log.load();
            let mut seqs = Vec::new();
            for i in 0..200u64 {
                let key = format!("race#{i}");
                seqs.push(
                    log.append_inbox(Transport::Relay, None, Some(&key), None, &item(i))
                        .unwrap(),
                );
            }
            seqs
        });
        // Compact repeatedly while the appender runs.
        for _ in 0..20 {
            log.lines = COMPACT_AT; // force the trigger each round
            log.maybe_compact().unwrap();
        }
        let seqs = appender.join().unwrap();
        let loaded = log_in(&dir).load();
        let unhandled: std::collections::HashSet<u64> =
            loaded.unhandled.iter().map(|e| e.seq).collect();
        for seq in seqs {
            assert!(
                unhandled.contains(&seq),
                "appended entry {seq} lost by a racing compaction"
            );
        }
    }

    /// codex df3f1a7: every crash prefix leaves a presentable event
    /// either unhandled in the WAL or absent from the durable cursor —
    /// never suppressed. Truncate the real file at every byte
    /// boundary and check the invariant at each.
    #[test]
    fn crash_prefix_never_suppresses_presentable() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_observation(Some("before"), None, false).unwrap();
        log.append_inbox(Transport::Poll, Some("target"), Some("k#t"), None, &item(1))
            .unwrap();
        let path = dir.join("github-o-r-abcd.jsonl");
        let full = std::fs::read(&path).unwrap();
        for cut in 0..=full.len() {
            std::fs::write(&path, &full[..cut]).unwrap();
            let loaded = log_in(&dir).load();
            let in_cursor = loaded.feed_ids.iter().any(|id| id == "target");
            let unhandled = loaded.unhandled.iter().any(|e| {
                matches!(
                    &e.item,
                    WaitItem::GithubEvent {
                        number: Some(1),
                        ..
                    }
                )
            });
            assert!(
                !in_cursor || unhandled,
                "prefix {cut}/{} suppressed the event (cursor={in_cursor}, unhandled={unhandled})",
                full.len()
            );
        }
    }

    // ── damaged logs: the shared identity model (wal-single-ingest-writer) ──

    /// Append a raw duplicate of an existing line (the duplicate-
    /// writer field shape: same seq re-allocated by a second process).
    fn duplicate_line_with(dir: &Path, replace: &[(&str, &str)]) {
        let path = dir.join("github-o-r-abcd.jsonl");
        let text = std::fs::read_to_string(&path).unwrap();
        let mut line = text.lines().last().unwrap().to_string();
        for (from, to) in replace {
            line = line.replace(from, to);
        }
        std::fs::write(&path, format!("{text}{line}\n")).unwrap();
    }

    #[test]
    fn field_shape_same_seq_same_event_collapses_and_plain_acks() {
        // The fsctl report: two inbox rows, same seq, same feed_id.
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_inbox(Transport::Poll, Some("f-522"), None, None, &item(522))
            .unwrap();
        duplicate_line_with(&dir, &[]);
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.unhandled.len(), 1, "one logical event");
        let rows = log_in(&dir).read_rows().unwrap().unwrap().rows;
        assert_eq!(rows.len(), 1, "one display row");
        // The manual-workaround shape: one PLAIN ack clears it.
        let mut log = log_in(&dir);
        log.load();
        log.append_ack(1).unwrap();
        assert!(log_in(&dir).load().unhandled.is_empty());
    }

    #[test]
    fn distinct_events_at_one_seq_stay_addressable_across_compaction() {
        // codex 0fb262b/77b5d97: same seq, DIFFERENT feed events —
        // nothing may be silently erased, a discriminated ack clears
        // exactly one, and the un-acked row survives a compaction.
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_inbox(Transport::Poll, Some("A"), None, None, &item(1))
            .unwrap();
        duplicate_line_with(
            &dir,
            &[("\"A\"", "\"B\""), ("\"number\":1", "\"number\":2")],
        );
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.unhandled.len(), 2, "both real events present");
        let rows = log_in(&dir).read_rows().unwrap().unwrap().rows;
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].ident, rows[1].ident);
        // Discriminated ack for the "A" row only.
        let ident_a = rows
            .iter()
            .find(|r| r.feed_id.as_deref() == Some("A"))
            .unwrap();
        let mut log = log_in(&dir);
        log.load();
        log.append_ack_ident(1, &ident_a.ident.clone()).unwrap();
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.unhandled.len(), 1, "only B remains open");
        assert!(matches!(
            &loaded.unhandled[0].item,
            WaitItem::GithubEvent {
                number: Some(2),
                ..
            }
        ));
        // Across a forced compaction + reload: the acked row is
        // handled (retained or folded), B is STILL unhandled.
        let mut log = log_in(&dir);
        log.load();
        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.unhandled.len(), 1, "compaction must not erase B");
        assert!(matches!(
            &loaded.unhandled[0].item,
            WaitItem::GithubEvent {
                number: Some(2),
                ..
            }
        ));
        let rows = log_in(&dir).read_rows().unwrap().unwrap().rows;
        let a = rows.iter().find(|r| r.feed_id.as_deref() == Some("A"));
        if let Some(a) = a {
            assert!(a.acked, "A's discriminated ack survived the rewrite");
        }
    }

    #[test]
    fn identity_less_identical_rows_group_and_poll_relay_pair_collapses() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        // Keyless, no feed id — identical complete content twice.
        log.append_inbox(Transport::Poll, None, None, Some(9), &item(3))
            .unwrap();
        duplicate_line_with(&dir, &[]);
        // The damaged poll/relay pair at one seq: poll row carries
        // feed_id + action key; the relay copy only the same key.
        log_in(&dir).load(); // no-op read
        let mut log = log_in(&dir);
        log.load();
        log.append_inbox(Transport::Poll, Some("F"), Some("k#9"), None, &item(4))
            .unwrap();
        duplicate_line_with(
            &dir,
            &[
                ("\"transport\":\"poll\"", "\"transport\":\"relay\""),
                ("\"feed_id\":\"F\",", ""),
            ],
        );
        let loaded = log_in(&dir).load();
        // Keyless identical pair grouped; poll/relay pair collapsed
        // under action-key-first identity → exactly two logical
        // events.
        assert_eq!(loaded.unhandled.len(), 2, "{:?}", loaded.unhandled);
        let rows = log_in(&dir).read_rows().unwrap().unwrap().rows;
        assert_eq!(rows.len(), 2);
        // The keyless group's hash discriminator clears the group.
        let keyless = rows.iter().find(|r| r.ident.starts_with("h:")).unwrap();
        let (kseq, kident) = (keyless.seq, keyless.ident.clone());
        let mut log = log_in(&dir);
        log.load();
        log.append_ack_ident(kseq, &kident).unwrap();
        assert_eq!(log_in(&dir).load().unhandled.len(), 1);
    }

    #[test]
    fn ack_appends_while_the_ingest_lease_is_held() {
        // The ingest lease gates TRANSPORTS, not the data path: the
        // ack CLI must append normally while a wait holds the lease
        // (codex b649c72).
        let dir = tempdir();
        let lease = IngestLease::try_acquire(&dir, "github-o-r-abcd")
            .unwrap()
            .unwrap();
        let mut log = log_in(&dir);
        let seq = log
            .append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .unwrap();
        let mut acker = log_in(&dir);
        acker.load();
        acker.append_ack(seq).unwrap();
        assert!(log_in(&dir).load().unhandled.is_empty());
        drop(lease);
    }

    #[test]
    fn baseline_copy_first_never_hides_a_live_copy() {
        // Append-order independence (codex 20cdd09/b649c72): the
        // BASELINE copy lands first, the live copy second — the group
        // must aggregate to LIVE-unhandled, not inherit the first
        // row's born-handled state.
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_baseline_inbox(Some("X"), None, Some(5), &item(9))
            .unwrap();
        // A live duplicate of the same logical event at the same seq
        // (duplicate-writer damage): flip baseline off on the raw
        // line.
        duplicate_line_with(&dir, &[("\"baseline\":true,", "")]);
        let loaded = log_in(&dir).load();
        assert_eq!(
            loaded.unhandled.len(),
            1,
            "a live copy keeps the group open regardless of order: {loaded:?}"
        );
        let rows = log_in(&dir).read_rows().unwrap().unwrap().rows;
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].baseline, "baseline aggregates over ALL copies");
        assert!(!rows[0].acked);
    }

    #[test]
    fn relay_copy_first_keeps_the_poll_twins_feed_id_across_compaction() {
        // The relay copy (action key only) lands BEFORE its poll twin
        // (feed id + key): the feed id must reach the cursor horizon
        // and survive compaction via the group's identity union
        // (codex 20cdd09/b649c72).
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_inbox(Transport::Relay, None, Some("k#7"), None, &item(7))
            .unwrap();
        // The poll twin at the SAME seq (duplicate-writer damage).
        let path = dir.join("github-o-r-abcd.jsonl");
        let text = std::fs::read_to_string(&path).unwrap();
        let line = text
            .lines()
            .last()
            .unwrap()
            .replace("\"transport\":\"relay\"", "\"transport\":\"poll\"")
            .replace(
                "\"action_key\":\"k#7\"",
                "\"feed_id\":\"F7\",\"action_key\":\"k#7\"",
            );
        std::fs::write(&path, format!("{text}{line}\n")).unwrap();
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.unhandled.len(), 1, "one logical event");
        assert!(
            loaded.feed_ids.contains(&"F7".to_string()),
            "the poll twin's feed id reaches the horizon: {:?}",
            loaded.feed_ids
        );
        // Ack it, force a compaction, reload: the identity union
        // (feed id AND key) survives the rewrite.
        let mut log = log_in(&dir);
        log.load();
        log.append_ack(1).unwrap();
        log.lines = COMPACT_AT;
        log.maybe_compact().unwrap();
        let loaded = log_in(&dir).load();
        assert!(loaded.unhandled.is_empty());
        assert!(
            loaded.feed_ids.contains(&"F7".to_string()),
            "feed id survives compaction: {:?}",
            loaded.feed_ids
        );
        assert!(loaded.action_keys.contains(&"k#7".to_string()));
    }

    #[test]
    fn baseline_inbox_is_born_handled_with_payload() {
        // github-watch-resilience: pre-watch history keeps its payload
        // for the timeline but never becomes backlog — one atomic
        // append, no ack record, warm cursor.
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_baseline_inbox(Some("10"), Some("k#1"), Some(500), &item(1))
            .unwrap();
        let loaded = log_in(&dir).load();
        assert!(loaded.warm);
        assert!(loaded.unhandled.is_empty(), "born handled: never backlog");
        assert_eq!(loaded.feed_ids, vec!["10".to_string()], "cursor seeded");
        assert_eq!(loaded.action_keys, vec!["k#1".to_string()]);
        let rows = log_in(&dir).read_rows().unwrap().unwrap().rows;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].acked && rows[0].baseline);
        assert_eq!(rows[0].event_at, Some(500));
        assert_eq!(rows[0].item, item(1), "payload preserved for display");
        // Crash-prefix: truncate at every byte — a baseline record can
        // never surface as presentable-unhandled.
        let path = dir.join("github-o-r-abcd.jsonl");
        let full = std::fs::read(&path).unwrap();
        for cut in 0..=full.len() {
            std::fs::write(&path, &full[..cut]).unwrap();
            let l = log_in(&dir).load();
            assert!(
                l.unhandled.is_empty(),
                "prefix {cut} made baseline history presentable"
            );
        }
    }

    #[test]
    fn baseline_inbox_ages_through_display_retention_without_acks() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        for i in 0..COMPACT_AT {
            let id = format!("{i}");
            log.append_baseline_inbox(Some(&id), None, Some(i as u64), &item(i as u64))
                .unwrap();
        }
        log.maybe_compact().unwrap();
        let rows = log_in(&dir).read_rows().unwrap().unwrap().rows;
        assert_eq!(rows.len(), DISPLAY_CAP, "handled retention applies");
        assert!(rows.iter().all(|r| r.baseline && r.acked));
        let text = std::fs::read_to_string(dir.join("github-o-r-abcd.jsonl")).unwrap();
        assert!(
            !text.contains("\"t\":\"ack\""),
            "born-handled needs no ack records"
        );
        // Reload: still no backlog, horizons intact.
        let loaded = log_in(&dir).load();
        assert!(loaded.unhandled.is_empty());
        assert_eq!(loaded.feed_ids.len(), LOG_IDENTITY_CAP);
    }

    #[test]
    fn compaction_retains_recent_handled_for_display_with_ack_state() {
        // log-timeline-github-events: the newest DISPLAY_CAP handled
        // records survive compaction VERBATIM with their acks (no
        // re-presentation after reload); older handled fold to
        // identity obs; unhandled stays lossless; horizons intact.
        let dir = tempdir();
        let mut log = log_in(&dir);
        let total = COMPACT_AT;
        let unhandled_seq = log
            .append_inbox(
                Transport::Poll,
                Some("keep-unhandled"),
                None,
                None,
                &item(1),
            )
            .unwrap();
        for i in 0..total {
            let id = format!("{i}");
            let seq = log
                .append_inbox(
                    Transport::Poll,
                    Some(&id),
                    Some(&format!("k#{i}")),
                    Some(1_000_000 + i as u64),
                    &item(i as u64),
                )
                .unwrap();
            log.append_ack(seq).unwrap();
        }
        log.maybe_compact().unwrap();

        let rows = log_in(&dir).read_rows().unwrap().unwrap().rows;
        let handled: Vec<_> = rows.iter().filter(|r| r.acked).collect();
        assert_eq!(
            handled.len(),
            DISPLAY_CAP,
            "exactly the display bound of handled rows survives"
        );
        // The newest ones, payload + event time intact.
        let newest = handled.last().unwrap();
        assert_eq!(newest.item, item((total - 1) as u64));
        assert_eq!(newest.event_at, Some(1_000_000 + (total as u64) - 1));
        let oldest_retained = handled.first().unwrap();
        assert_eq!(
            oldest_retained.item,
            item((total - DISPLAY_CAP) as u64),
            "age-out is exactly at the bound"
        );
        // Ack state survives: reload re-presents ONLY the unhandled row.
        let loaded = log_in(&dir).load();
        assert_eq!(loaded.unhandled.len(), 1);
        assert_eq!(loaded.unhandled[0].seq, unhandled_seq);
        // Horizons unaffected by retention: newest CAP identities.
        assert_eq!(loaded.feed_ids.len(), LOG_IDENTITY_CAP);
        assert!(loaded.feed_ids.contains(&format!("{}", total - 1)));
        assert_eq!(loaded.action_keys.len(), LOG_IDENTITY_CAP);
    }

    #[test]
    fn foreign_records_skip_but_preserve_and_reserve_seq() {
        // event-log-format-compat: unknown t, future v, and a known t
        // with drifted fields are FOREIGN — no horizons, no backlog,
        // preserved verbatim, seq reserved (codex 7e6e585).
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .unwrap();
        let path = dir.join("github-o-r-abcd.jsonl");
        let unknown_kind = r#"{"t":"tombstone","v":1,"seq":90,"reason":"future"}"#;
        let future_v = r#"{"t":"inbox","v":99,"seq":42,"payload":{"shape":"unknowable"}}"#;
        let drifted = r#"{"t":"ack","v":1,"seq":"not-a-number"}"#;
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(&format!("{unknown_kind}\n{future_v}\n{drifted}\n"));
        std::fs::write(&path, &text).unwrap();

        let mut fresh = log_in(&dir);
        let loaded = fresh.load();
        assert!(loaded.warm, "foreign lines don't cost the warm start");
        assert!(!loaded.log_quarantined, "foreign is NOT corruption");
        assert_eq!(loaded.foreign, 3);
        assert_eq!(loaded.unhandled.len(), 1, "backlog untouched");
        assert_eq!(loaded.feed_ids, vec!["1".to_string()], "horizons untouched");
        // The allocator reserves ABOVE the highest foreign seq…
        let seq = fresh
            .append_inbox(Transport::Poll, Some("2"), None, None, &item(2))
            .unwrap();
        assert_eq!(seq, 91, "foreign seq 90 reserved the namespace");
        // …and the foreign lines survive the append round-trip
        // byte-verbatim.
        let text = std::fs::read_to_string(&path).unwrap();
        for line in [unknown_kind, future_v, drifted] {
            assert!(text.contains(line), "foreign line lost: {line}");
        }
    }

    #[test]
    fn foreign_lines_survive_compaction_and_keep_the_reservation() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        for i in 0..COMPACT_AT {
            let id = format!("{i}");
            let seq = log
                .append_inbox(Transport::Poll, Some(&id), None, None, &item(1))
                .unwrap();
            log.append_ack(seq).unwrap();
        }
        let path = dir.join("github-o-r-abcd.jsonl");
        let high = r#"{"t":"inbox","v":99,"seq":900000,"payload":true}"#;
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(&format!("{high}\n"));
        std::fs::write(&path, &text).unwrap();

        let mut fresh = log_in(&dir);
        fresh.load();
        fresh.lines = COMPACT_AT; // force the trigger
        fresh.maybe_compact().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains(high),
            "reservation-holding line compacted away"
        );
        let mut reloaded = log_in(&dir);
        reloaded.load();
        let seq = reloaded
            .append_inbox(Transport::Poll, Some("x"), None, None, &item(9))
            .unwrap();
        assert_eq!(seq, 900_001, "no seq reuse after compaction + reload");
    }

    #[test]
    fn foreign_custody_cap_is_exact_and_reservations_die_with_dropped_lines() {
        // codex 777eee9: EXACTLY the newest cap foreign lines survive
        // — an older high-seq line is NOT immortal; its reservation
        // dies with it, and reload allocates above the highest
        // RETAINED seq.
        let dir = tempdir();
        let mut log = log_in(&dir);
        for i in 0..COMPACT_AT {
            let id = format!("{i}");
            let seq = log
                .append_inbox(Transport::Poll, Some(&id), None, None, &item(1))
                .unwrap();
            log.append_ack(seq).unwrap();
        }
        let path = dir.join("github-o-r-abcd.jsonl");
        let mut text = std::fs::read_to_string(&path).unwrap();
        // OLDEST foreign line holds a huge seq; then >cap newer ones.
        text.push_str("{\"t\":\"future\",\"v\":9,\"seq\":800000}\n");
        let extra = 5;
        for i in 0..(LOG_IDENTITY_CAP + extra) {
            text.push_str(&format!(
                "{{\"t\":\"future\",\"v\":9,\"seq\":{}}}\n",
                10_000 + i
            ));
        }
        std::fs::write(&path, &text).unwrap();

        let mut fresh = log_in(&dir);
        fresh.load();
        fresh.lines = COMPACT_AT; // force the trigger
        let dropped = fresh.maybe_compact().unwrap();
        assert_eq!(dropped, extra + 1, "exact cap: oldest lines drop, counted");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("800000"),
            "an old high-seq foreign line must not be immortal"
        );
        let foreign_lines = text.lines().filter(|l| l.contains("future")).count();
        assert_eq!(foreign_lines, LOG_IDENTITY_CAP);

        let mut reloaded = log_in(&dir);
        reloaded.load();
        let seq = reloaded
            .append_inbox(Transport::Poll, Some("x"), None, None, &item(9))
            .unwrap();
        let max_retained = 10_000 + (LOG_IDENTITY_CAP + extra - 1) as u64;
        assert_eq!(
            seq,
            max_retained + 1,
            "allocates above the highest RETAINED reservation"
        );
    }

    #[test]
    fn seq_exhaustion_fails_cleanly_never_wraps() {
        // codex 777eee9: u64::MAX is in the accepted framing domain.
        let dir = tempdir();
        let path = dir.join("github-o-r-abcd.jsonl");
        std::fs::write(
            &path,
            format!("{{\"t\":\"future\",\"v\":9,\"seq\":{}}}\n", u64::MAX),
        )
        .unwrap();
        let mut log = log_in(&dir);
        let loaded = log.load();
        assert_eq!(loaded.foreign, 1);
        let err = log
            .append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .expect_err("exhausted namespace must error, not wrap");
        assert!(err.to_string().contains("exhausted"), "{err}");
        // Observations and acks (no allocation) still work.
        log.append_observation(Some("2"), None, false).unwrap();
    }

    #[test]
    fn all_foreign_log_is_not_warm() {
        // A future format under this binary's custody must baseline —
        // a warm empty cursor would replay the feed's history.
        let dir = tempdir();
        let path = dir.join("github-o-r-abcd.jsonl");
        std::fs::write(&path, "{\"t\":\"inbox\",\"v\":99,\"seq\":7}\n").unwrap();
        let loaded = log_in(&dir).load();
        assert!(!loaded.warm);
        assert!(!loaded.log_quarantined);
        assert_eq!(loaded.foreign, 1);
    }

    #[test]
    fn new_records_stamp_v1_and_garbage_rules_hold() {
        let dir = tempdir();
        let mut log = log_in(&dir);
        log.append_inbox(Transport::Poll, Some("1"), None, None, &item(1))
            .unwrap();
        log.append_observation(Some("2"), None, false).unwrap();
        log.append_ack(1).unwrap();
        let text = std::fs::read_to_string(dir.join("github-o-r-abcd.jsonl")).unwrap();
        for line in text.lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["v"], 1, "every written record carries v: {line}");
        }
        // Interior non-JSON is still corruption, not foreign.
        let path = dir.join("github-o-r-abcd.jsonl");
        std::fs::write(&path, format!("plain garbage\n{text}")).unwrap();
        let loaded = log_in(&dir).load();
        assert!(loaded.log_quarantined);
    }

    fn tempdir() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "clank-gh-event-log-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // ── the ingest lease: one writer, tailers present (wal-single-ingest-writer) ──

    #[test]
    fn ingest_lease_is_exclusive_and_freed_on_drop() {
        let dir = wal_tempdir();
        let a = crate::cli::github::log::IngestLease::try_acquire(&dir, "k").unwrap();
        assert!(a.is_some());
        assert!(
            crate::cli::github::log::IngestLease::try_acquire(&dir, "k")
                .unwrap()
                .is_none(),
            "held lease reads as CONTENDED, not an error"
        );
        assert!(
            crate::cli::github::log::IngestLease::try_acquire(&dir, "other")
                .unwrap()
                .is_some(),
            "leases are per source"
        );
        drop(a);
        // NOT instantaneous under concurrent forks: an `flock` lives on
        // the open file DESCRIPTION, `fork()` duplicates the fd into the
        // child, and `O_CLOEXEC` closes it only at `exec()`. So while any
        // other test in this binary spawns a process, a dropped holder's
        // lock can still be held by that child for the fork→exec window.
        // The property under test is that the drop RELEASES, not that it
        // releases within one instruction.
        let freed = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            crate::cli::github::log::IngestLease::try_acquire(&dir, "k")
                .unwrap()
                .is_some()
        });
        assert!(freed, "dropping the holder frees the lease");
        // A REAL failure (the "dir" is a file) is an error, never
        // contention (codex 8bf682e).
        let file_path = dir.join("not-a-dir");
        std::fs::write(&file_path, b"x").unwrap();
        assert!(
            crate::cli::github::log::IngestLease::try_acquire(&file_path, "k").is_err(),
            "an unusable dir must surface as an error"
        );
    }

    // ── the WAL wiring: offline catch-up end to end ──

    pub(in crate::cli::github) fn wal_tempdir() -> std::path::PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "clank-gh-wal-wiring-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(in crate::cli::github) fn open_log(
        dir: &std::path::Path,
    ) -> crate::cli::github::log::EventLog {
        crate::cli::github::log::EventLog::open(dir, "t").unwrap()
    }

    /// Another process's hold on each of `logs`' sidecars, until
    /// released or dropped.
    pub(crate) struct Held(Vec<PathBuf>);

    /// Hold `logs` (events dir, source key) elsewhere.
    pub(crate) fn hold(logs: &[(&Path, &str)]) -> Held {
        let paths: Vec<PathBuf> = logs
            .iter()
            .map(|(dir, key)| EventLog::open(dir, key).unwrap().lock_path)
            .collect();
        super::elsewhere::hold(&paths);
        Held(paths)
    }

    /// Hold the ingest lease of each of `sources` (events dir, source
    /// key) elsewhere.
    pub(crate) fn hold_leases(sources: &[(&Path, &str)]) -> Held {
        let paths: Vec<PathBuf> = sources
            .iter()
            .map(|(dir, key)| super::IngestLease::path(dir, key))
            .collect();
        super::elsewhere::hold(&paths);
        Held(paths)
    }

    /// Another process's hold on the lock at each of `paths`, until
    /// released or dropped.
    pub(crate) fn hold_paths(paths: &[PathBuf]) -> Held {
        super::elsewhere::hold(paths);
        Held(paths.to_vec())
    }

    /// Whether a take of `source`'s ingest lease ever waited on its
    /// holder elsewhere.
    pub(crate) fn lease_waited(events_dir: &Path, source_key: &str) -> bool {
        super::elsewhere::waited(&super::IngestLease::path(events_dir, source_key))
    }

    impl Held {
        pub(crate) fn release(self) {
            drop(self);
        }

        /// The held locks' paths.
        pub(crate) fn paths(&self) -> &[PathBuf] {
            &self.0
        }
    }

    /// How many times a blocking take of `path` has gone to sleep on its
    /// holder elsewhere.
    pub(crate) fn blocked(path: &Path) -> usize {
        super::elsewhere::blocked(path)
    }

    impl Drop for Held {
        fn drop(&mut self) {
            super::elsewhere::release(&self.0);
        }
    }

    /// `f`'s answer, run on a thread of its own: a panic naming `what`
    /// when it takes longer than any operation that waits for nothing can.
    pub(crate) fn within<T: Send + 'static>(
        what: &str,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (done, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(f());
        });
        answer
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_else(|_| panic!("{what} waited on a held sidecar"))
    }

    /// `f`, and how many sidecar acquisitions it attempted on this thread.
    pub(crate) fn counted<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let before = super::acquisitions();
        let out = f();
        (out, super::acquisitions() - before)
    }

    /// A loop read of a log another process holds answers at once that
    /// the source is unavailable, naming it, and never reads as empty;
    /// once released it reads the rows. A waiting read is untouched.
    #[test]
    fn a_held_log_is_unavailable_to_the_loop_not_empty() {
        let dir = wal_tempdir();
        let mut log = open_log(&dir);
        log.append_inbox(Transport::Command, Some("a"), None, None, &item(1))
            .unwrap();
        let held = hold(&[(&dir, "t")]);
        let reader = dir.clone();
        let (contended, unavailable) = within("a loop read", move || {
            let sidecars = Sidecars::never_waiting();
            let read = sidecars.read_rows(&open_log(&reader), "src").unwrap();
            (matches!(read, Tried::Contended), sidecars.unavailable())
        });
        assert!(contended, "a held log is contended, not rows");
        assert_eq!(unavailable, ["src".to_string()].into());
        held.release();
        let sidecars = Sidecars::never_waiting();
        let Tried::Ran(Some(read)) = sidecars.read_rows(&log, "src").unwrap() else {
            panic!("a free log reads")
        };
        assert_eq!(read.rows.len(), 1);
        assert!(!sidecars.contended());
        let Tried::Ran(Some(read)) = Sidecars::waiting().read_rows(&log, "src").unwrap() else {
            panic!("a waiting read reads")
        };
        assert_eq!(read.rows.len(), 1);
    }

    /// A loop read of a log whose sidecar another open file has flocked
    /// is contended at once. Nothing is asserted after the release: a
    /// spawn on another test's thread may still hold a copy of that fd.
    #[test]
    fn a_log_flocked_elsewhere_is_contended_for_the_loop() {
        let dir = wal_tempdir();
        let log = open_log(&dir);
        let flocked = log.sidecar(true, Locking::Wait).unwrap().unwrap();
        let reader = dir.clone();
        let contended = within("a loop read", move || {
            matches!(
                Sidecars::never_waiting()
                    .read_rows(&open_log(&reader), "t")
                    .unwrap(),
                Tried::Contended
            )
        });
        assert!(contended);
        drop(flocked);
    }

    /// A loop read takes its sidecar once.
    #[test]
    fn a_loop_read_takes_its_sidecar_once() {
        let dir = wal_tempdir();
        let mut log = open_log(&dir);
        log.append_inbox(Transport::Command, Some("a"), None, None, &item(1))
            .unwrap();
        let (read, taken) = counted(|| Sidecars::never_waiting().read_rows(&log, "t"));
        assert!(matches!(read.unwrap(), Tried::Ran(Some(_))));
        assert_eq!(taken, 1);
    }

    #[test]
    fn a_legacy_event_row_still_decodes_and_stays_byte_identical() {
        // Every row logged before the reference existed lacks the key.
        // It must decode (serde default) AND re-serialize unchanged,
        // or the WAL rewrites itself on first read.
        let legacy = r#"{"kind":"github_event","repo":"o/r","event":"pr_comment","detail":"review","number":42,"title":"t","actor":"a","url":"u"}"#;
        let item: clank_core::wait::WaitItem =
            serde_json::from_str(legacy).expect("legacy rows must still decode");
        match &item {
            clank_core::wait::WaitItem::GithubEvent { content, .. } => {
                assert!(content.is_none(), "absent, not defaulted to something");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            serde_json::to_string(&item).unwrap(),
            legacy,
            "a legacy row must round-trip byte-for-byte"
        );
    }
}
