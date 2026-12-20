//! Provider-aware terminal input shared by nudges, events, recovery, the web
//! bridge and user commands: the one boundary every pane write crosses.
//! Callers resolve target identity; accepted terminal bytes do not prove a stopped turn.
//!
//! Four rules hold here and nowhere else:
//!
//! - Ordinary text is an [`Admitted`]: structural control bytes are made
//!   inert and a leading `!` cannot reach a harness's shell-mode trigger.
//! - A prompt typed into Claude, Codex or agy by a nudge, an event wake or
//!   a recovery send ([`deliver`]) is typed only into an empty input, and
//!   is delivered only when the harness's own record says so. A harness
//!   whose input cannot be read (Grok, OpenCode) is typed into unread only
//!   by `clank nudge` and a person's order.
//! - A person's order from the remote ([`say_to_pane_for_tool`]) is typed
//!   and submitted whatever the screen shows, except into shell mode: an
//!   input read as in it is left first, or the order is not typed.
//! - Every write sequence holds the pane's one cross-process lock
//!   ([`lock_pane`]) from its look through its last byte.
//!
//! The user-command writer ([`type_user_command`]) is the only pane writer
//! that takes a raw line, and it takes only a [`Command`](super::user_command::request::Command).

use super::composer::Composer;
use super::open_zellij::PaneWrite;
use super::prompt_record::{Offloaded, Receipts, Stored};
use super::zellij_endpoint::Endpoint;
use clank_core::Tool;

/// The two actions that say `text` to a pane and press Enter, as
/// argv after the session prefix; nothing for empty text. The text
/// follows `--`, so a message beginning with `-` is a message, not a
/// flag. Enter is byte 13 through `write`, not a newline through
/// `write-chars`: a newline is what a multi-line paste is made of,
/// and a chat prompt treats those differently from Return.
/// Codex uses its own submit sequence below; a bare CR can insert a
/// newline even after the paste-burst window has elapsed.
///
/// Not a pane MUTATION in the ownership gate's sense: typing into a
/// pane leaves its place in the layout to the reconciler, which is
/// what that gate protects.
pub(crate) fn say_argvs(pane: &str, text: &str) -> Option<[Vec<String>; 2]> {
    if text.is_empty() {
        return None;
    }
    Some([chars_argv(pane, text), enter_argv(pane)])
}

fn chars_argv(pane: &str, text: &str) -> Vec<String> {
    ["action", "write-chars", "-p", pane, "--", text]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Kitty keyboard protocol's Enter press: CSI 13;1:1u. Codex's TUI
/// distinguishes this from the raw CR used by shells and other agents.
pub(crate) fn codex_submit_argv(pane: &str) -> Vec<String> {
    [
        "action", "write", "-p", pane, "27", "91", "49", "51", "59", "49", "58", "49", "117",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Tab: Codex submits it at once when idle, and queues it behind a running
/// turn.
pub(crate) fn codex_queue_argv(pane: &str) -> Vec<String> {
    ["action", "write", "-p", pane, "9"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Use Ctrl+C for Grok, matching the installed harness and observed behavior.
/// Other harnesses use Escape. Select the key from the pane's tool,
/// never from an inherited environment variable in the web server.
pub(crate) fn stop_argv(pane: &str, tool: clank_core::vocab::Tool) -> Vec<String> {
    let byte = if tool == clank_core::vocab::Tool::Grok {
        "3"
    } else {
        "27"
    };
    ["action", "write", "-p", pane, byte]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Interrupt `pane`'s turn with its tool's key, under the pane's lock,
/// for the person at the remote whose stop `input` carries. Writes no
/// text, so it needs no reading of the input.
pub(crate) fn stop_pane(
    session: &Endpoint,
    pane: &str,
    tool: Tool,
    _input: &crate::upgrade::RemoteInput,
) -> Result<(), PaneWrite> {
    run_sync(async {
        let _lock =
            lock_pane(session, pane).map_err(|e| PaneWrite::NotStarted(format!("{e:#}")))?;
        Zellij { session, pane }.write(stop_argv(pane, tool)).await
    })
}

/// Text an ordinary path may type into, or hand natively to, a harness:
/// built only by [`Admitted::new`], so a caller cannot pass raw text.
///
/// - CRLF and lone CR become LF: a CR would submit mid-message and start
///   the rest on an empty prompt. LF stays, as the multi-line mechanism.
/// - Tab becomes a space: Tab is Codex's submit and queue key.
/// - Every other control character, ESC, DEL and C1 included, becomes
///   U+FFFD, so the change is visible: Esc interrupts, and a CSI sequence
///   can be a key such as the kitty Enter.
/// - A `!` opening the text after its leading whitespace gets U+00B7 `·`
///   before it, so no harness reads it as the shell-mode trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted(String);

impl Admitted {
    pub(crate) fn new(raw: &str) -> Self {
        let mut text = neutralised(raw);
        let lead = text.len() - text.trim_start().len();
        if text[lead..].starts_with('!') {
            text.insert(lead, BANG_GUARD);
        }
        Admitted(text)
    }

    /// The admitted text.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The fixed non-whitespace character put before a leading `!`: every
/// harness's trigger is a `!` as the input's first character, and nothing
/// trims a non-whitespace character away.
const BANG_GUARD: char = '\u{b7}';

fn neutralised(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push(' '),
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// A live observation that Claude Code runs a user command typed as
/// `!<line>` into its empty input followed by Enter as one bash command,
/// for lines up to `max_command` characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UserCommandEvidence {
    /// The Claude Code version observed, as the harness reports it.
    pub(crate) version: &'static str,
    /// The longest line observed to run whole.
    pub(crate) max_command: usize,
    /// What was typed and seen: quotes, `$`, a line at the bound, how the
    /// shell mode drew in an `--ansi` dump, and whether a Stop hook fired.
    pub(crate) how: &'static str,
}

/// The committed observation for the user-command keystrokes. While None,
/// every user command is refused at dispatch.
pub(crate) const USER_COMMAND_EVIDENCE: Option<UserCommandEvidence> = Some(UserCommandEvidence {
    version: "2.1.308",
    max_command: 2000,
    how: "2026-11-26, a throwaway detached zellij 0.46.0 session, Claude Code in an empty \
          scratch dir. `write-chars '!echo clank-probe \"a b\" $HOME'` into the empty input, \
          then `write 13`, ran it as one bash command: `clank-probe a b /Users/<user>`, the \
          double-quoted words one argument, `$HOME` expanded, a single-quoted `'$q'` kept. \
          Lines of 1037 to 3037 characters ran whole (`| wc -c` counted every byte); lines of \
          3137, 3937 and 3957 lost one 1022-byte chunk, so the bound is 2000. Typed, bash mode \
          draws `! ` in colour 211 where the `❯` was, both rules in 211, and the footer `! for \
          shell mode`. Each command's output then started a model turn, and a Stop hook fired \
          once per command; UserPromptSubmit never did.",
});

/// One pane's terminal, as the write sequences reach it.
pub(crate) trait Terminal {
    /// The pane's screen with its colours kept, or `None` when it could not
    /// be read within its budget.
    async fn dump(&self) -> Option<String>;
    /// One bounded write action; a failure says whether anything ran.
    async fn write(&self, argv: Vec<String>) -> Result<(), PaneWrite>;
}

/// A zellij pane.
pub(crate) struct Zellij<'a> {
    pub(crate) session: &'a Endpoint,
    pub(crate) pane: &'a str,
}

impl Terminal for Zellij<'_> {
    async fn dump(&self) -> Option<String> {
        super::open_zellij::dump_pane_screen(self.session, self.pane).await
    }

    async fn write(&self, argv: Vec<String>) -> Result<(), PaneWrite> {
        super::open_zellij::write_pane_action_classified(self.session, self.pane, &argv).await
    }
}

/// The one write lock of a pane, held from a sequence's look through its
/// last byte, across processes. Released when dropped.
pub(crate) struct PaneLock {
    _file: std::fs::File,
}

/// Block until this process holds the lock of `pane` in `session`. Async
/// callers take it through `event_interrupt::blocking`, off the executor.
pub(crate) fn lock_pane(session: &Endpoint, pane: &str) -> anyhow::Result<PaneLock> {
    super::monitor::ensure_runtime_dir().map_err(anyhow::Error::msg)?;
    let dir = super::monitor::runtime_dir(rustix::process::getuid().as_raw());
    lock_pane_in(&dir, &lock_key(session), pane)
}

/// A server's lock namespace: its socket path, which no two live servers
/// share, so pane ids that repeat across servers lock apart.
fn lock_key(session: &Endpoint) -> String {
    session.socket().to_string_lossy().into_owned()
}

fn lock_pane_in(dir: &std::path::Path, session: &str, pane: &str) -> anyhow::Result<PaneLock> {
    Ok(reserve_in(dir, session, pane, Reserve::Wait)?.expect("a waiting lock is taken"))
}

/// How a writer takes a pane's lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reserve {
    /// Block until it is free.
    Wait,
    /// Take it only if it is free now: for the monitor's own writers, whose
    /// authorisation would be stale behind a user command typed meanwhile.
    Defer,
}

/// The lock of `pane` in `session`, or `None` when `how` is `Defer` and
/// another writer holds it.
fn reserve_in(
    dir: &std::path::Path,
    session: &str,
    pane: &str,
    how: Reserve,
) -> anyhow::Result<Option<PaneLock>> {
    use anyhow::Context;
    use std::os::unix::fs::OpenOptionsExt;
    let path = pane_lock_path(dir, session, pane);
    // Never unlinked: replacing a locked inode would admit a second holder.
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .with_context(|| format!("opening pane lock `{}`", path.display()))?;
    if how == Reserve::Defer {
        let taken = clank_user_config::lease::take(&file)
            .with_context(|| format!("locking `{}`", path.display()))?;
        return Ok(taken.then_some(PaneLock { _file: file }));
    }
    loop {
        let Err(error) = rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive) else {
            return Ok(Some(PaneLock { _file: file }));
        };
        let error = std::io::Error::from(error);
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error).with_context(|| format!("locking `{}`", path.display()));
        }
    }
}

fn pane_lock_path(dir: &std::path::Path, session: &str, pane: &str) -> std::path::PathBuf {
    // Length-delimited, so no two (session, pane) pairs share a name.
    let mut hash = blake3::Hasher::new();
    for field in [session, pane] {
        hash.update(&(field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    dir.join(format!("pane-{}.lock", &hash.finalize().to_hex()[..32]))
}

async fn lock_pane_async(session: &Endpoint, pane: &str, how: Reserve) -> Result<PaneLock, String> {
    let key = lock_key(session);
    let taken = super::event_interrupt::blocking(|| {
        super::monitor::ensure_runtime_dir().map_err(anyhow::Error::msg)?;
        let dir = super::monitor::runtime_dir(rustix::process::getuid().as_raw());
        reserve_in(&dir, &key, pane, how)
    });
    match taken {
        Ok(Some(lock)) => Ok(lock),
        Ok(None) => Err(RESERVED.to_string()),
        Err(e) => Err(format!("{e:#}")),
    }
}

/// Why a deferring writer typed nothing.
const RESERVED: &str = "its pane is reserved by another clank writer; nothing was typed";

/// Run `work` to completion from synchronous code that is off the async
/// executor: on the runtime it belongs to, or a small one of its own.
fn run_sync<F: std::future::Future>(work: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.block_on(work),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread runtime")
            .block_on(work),
    }
}

/// Where an ordinary write goes: the pane, the tool it runs, and the agent
/// whose binding names the record that confirms it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Target<'a> {
    pub(crate) session: &'a Endpoint,
    pub(crate) pane: &'a str,
    pub(crate) tool: Tool,
    pub(crate) repo: &'a std::path::Path,
    pub(crate) label: &'a clank_core::ids::AgentLabel,
}

impl Target<'_> {
    fn receipts(&self) -> Offloaded<Stored> {
        Offloaded::new(Stored {
            repo: self.repo.to_path_buf(),
            label: self.label.clone(),
        })
    }
}

/// Interrupt the agent's current turn, then submit `text`.
///
/// In THAT order. It used to submit first and interrupt after, and for a
/// deliberate reason: Claude queues an Enter pressed during a busy turn
/// and sends queued messages after Esc, so for a BUSY agent the message
/// survived. An IDLE one — the usual reason for a nudge, since the usual
/// cause is a stop hook that failed to park — started a turn on the
/// message and was then interrupted out of that very turn. Observed in
/// `~/src/life`, where the instruction to repair a stale binding arrived
/// and was cancelled before it could be acted on.
///
/// What this order GUARANTEES is narrow and exact: clank's own interrupt
/// never follows clank's own message. For an IDLE agent that is the whole
/// fix: an idle Claude is sent no interrupt key, and for every other
/// provider below the key is inert at an idle prompt, so the message starts
/// a turn nothing cancels.
///
/// For a BUSY agent the terminal fallback is BEST-EFFORT, and says so. The
/// message is typed straight after the interrupt key, with no fixed pause:
/// a terminal gives no "ready" acknowledgement, and an arbitrary delay
/// would only move the race rather than end it (codex on 307bbb3). What
/// becomes of input that arrives while a turn is still being cancelled is
/// the provider's, and it is established for one of them:
///
/// - Claude Code: its interactive-mode documentation says Enter while busy
///   QUEUES the message and Escape sends queued messages next — the
///   behaviour the old order relied on. Documented, not live-verified for
///   input landing mid-cancellation.
/// - Codex, Grok, opencode: not established. A message typed during a
///   cancellation may be queued, kept as a draft, or lost with the turn.
///   For Grok specifically, queue survival across a cancellation has never
///   been verified.
///
/// Interrupting an idle agent first is harmless for every provider clank
/// sends the key to idle, which is what makes this order safe. Taken from
/// each installed binary's own help text, so the claim can be re-checked
/// when one is upgraded:
///
/// - Claude Code (Esc): interrupts a running turn. Idle it is not inert: a
///   key typed straight after it was seen swallowed, so it is sent only
///   while Claude's own hint says a turn runs.
/// - Codex (Esc): interrupts a running turn. Idle, one Esc arms "again to
///   edit previous message"; typing disarms it. Its quit is Ctrl+C, which
///   clank never sends it.
/// - Grok (Ctrl+C): cancels a running turn. Idle with an empty prompt it
///   has no action — Grok quits on Ctrl+Q. Two limits it documents itself:
///   with a draft in the composer the first press clears the draft
///   instead of cancelling, and a further Ctrl+C while a cancel is in
///   progress "escalates toward quit".
/// - opencode (Esc): interrupts a running turn; idle, no documented
///   action. Its Ctrl+C arms an exit, which is why clank sends it Esc.
///
/// One caller never sends two interrupt keys in a row: the message always
/// sits between them. Two callers racing at one pane could, and nothing
/// here prevents that.
///
/// Accepted bytes prove neither that a turn stopped nor that the message
/// was read. On failure nothing is resent, and neither failure is called
/// safe to repeat. An interrupt whose delivery was not confirmed stops the
/// sequence before any message is typed — but the transport reports a
/// timeout as "acceptance is unknown", so the key may have landed, and a
/// blind retry could send a second interrupt into a cancellation already
/// under way, which for Grok escalates toward quit.
///
/// `clank nudge` is the escape hatch for a stuck agent. Into Claude and
/// Codex it types by [`deliver`], as every automatic writer does; Grok and
/// OpenCode, whose input cannot be read, get the interrupt key, the text
/// and Enter unread, and only the transport answers for them.
pub(crate) async fn nudge(target: Target<'_>, text: &Admitted) -> Result<Delivered, Unconfirmed> {
    let _permit =
        crate::upgrade::writing().map_err(|stale| Unconfirmed::Refused(stale.to_string()))?;
    let _lock = lock_pane_async(target.session, target.pane, Reserve::Wait)
        .await
        .map_err(Unconfirmed::Refused)?;
    let term = Zellij {
        session: target.session,
        pane: target.pane,
    };
    interrupt_then_type(&term, &mut target.receipts(), target, text).await
}

async fn interrupt_and_submit_reserving(
    target: Target<'_>,
    text: &Admitted,
    how: Reserve,
) -> Result<Delivered, Unconfirmed> {
    let _lock = lock_pane_async(target.session, target.pane, how)
        .await
        .map_err(Unconfirmed::Refused)?;
    let term = Zellij {
        session: target.session,
        pane: target.pane,
    };
    interrupt_and_submit_on(&term, &mut target.receipts(), target, text).await
}

/// [`wake_for_events_async`] on a supplied terminal and record, the lock
/// already held, so the keys it sends can be recorded and the records it
/// reads scripted.
async fn interrupt_and_submit_on(
    term: &impl Terminal,
    receipts: &mut impl Receipts,
    target: Target<'_>,
    text: &Admitted,
) -> Result<Delivered, Unconfirmed> {
    if text.is_empty() {
        return Err(Unconfirmed::Empty);
    }
    if !readable(target.tool) {
        return Err(Unconfirmed::Refused(unreadable(target.tool)));
    }
    Ok(deliver(term, receipts, target, text, true).await?)
}

/// The manual nudge's sequence, on a supplied terminal and record.
async fn interrupt_then_type(
    term: &impl Terminal,
    receipts: &mut impl Receipts,
    target: Target<'_>,
    text: &Admitted,
) -> Result<Delivered, Unconfirmed> {
    if text.is_empty() {
        return Err(Unconfirmed::Empty);
    }
    if readable(target.tool) {
        return Ok(deliver(term, receipts, target, text, true).await?);
    }
    let (pane, tool) = (target.pane, target.tool);
    let unconfirmed = |e: PaneWrite| anyhow::anyhow!("{e}");
    term.write(stop_argv(pane, tool))
        .await
        .map_err(|e| Unconfirmed::Interrupt(unconfirmed(e)))?;
    for argv in say_argvs(pane, text.as_str()).expect("the text is not empty") {
        term.write(argv)
            .await
            .map_err(|e| Unconfirmed::Submit(unconfirmed(e)))?;
    }
    Ok(Delivered::Unread)
}

/// Type `text` into the pane and submit it the way its tool expects, and
/// nothing else: never an interrupt key. Bounded; a failure says whether
/// nothing was written or some of it may have been. A refusal, or a pane
/// another writer holds, is `NotStarted`: the monitor's typed sends defer
/// rather than wait.
pub(crate) async fn submit_async(
    target: Target<'_>,
    text: &Admitted,
) -> Result<Delivered, PaneWrite> {
    let _permit =
        crate::upgrade::writing().map_err(|stale| PaneWrite::NotStarted(stale.to_string()))?;
    let _lock = lock_pane_async(target.session, target.pane, Reserve::Defer)
        .await
        .map_err(PaneWrite::NotStarted)?;
    let term = Zellij {
        session: target.session,
        pane: target.pane,
    };
    submit_on(&term, &mut target.receipts(), target, text).await
}

/// [`submit_async`] on a supplied terminal and record, the lock already
/// held.
async fn submit_on(
    term: &impl Terminal,
    receipts: &mut impl Receipts,
    target: Target<'_>,
    text: &Admitted,
) -> Result<Delivered, PaneWrite> {
    if text.is_empty() {
        return Err(PaneWrite::NotStarted("there was nothing to say".into()));
    }
    if !readable(target.tool) {
        return Err(PaneWrite::NotStarted(unreadable(target.tool)));
    }
    deliver(term, receipts, target, text, false)
        .await
        .map_err(|failed| match failed {
            Failed::NotSent(why) => PaneWrite::NotStarted(why),
            Failed::Interrupt(why) | Failed::Indeterminate(why) => PaneWrite::Unknown(why),
        })
}

/// A fresh prompt is the handoff across native cancellation hooks. User content
/// stays in its durable inbox: `hint` only names the pending events to read.
/// Role is deliberately resolved by Clank when the target reads, never captured
/// in terminal text before interruption. No receipt or acknowledgement is forged.
///
/// A pane another writer holds is `Refused`, leaving delivery pending: the
/// monitor runs these, and must not wait on a user command's reservation.
pub(crate) async fn wake_for_events_async(
    target: Target<'_>,
    hint: &Admitted,
) -> Result<Delivered, Unconfirmed> {
    let _permit =
        crate::upgrade::writing().map_err(|stale| Unconfirmed::Refused(stale.to_string()))?;
    interrupt_and_submit_reserving(target, hint, Reserve::Defer).await
}

/// How a prompt reached the harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivered {
    /// The harness recorded the whole text.
    Whole,
    /// Typed into a harness whose input and record clank cannot read: only
    /// the transport accepted it.
    Unread,
}

/// Why [`deliver`] cannot say the prompt arrived.
#[derive(Debug)]
enum Failed {
    /// Nothing was written.
    NotSent(String),
    /// The interrupt key's delivery was not confirmed; nothing followed it.
    Interrupt(String),
    /// Bytes may have arrived.
    Indeterminate(String),
}

impl From<Failed> for Unconfirmed {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::NotSent(why) => Unconfirmed::Refused(why),
            Failed::Interrupt(why) => Unconfirmed::Interrupt(anyhow::anyhow!(why)),
            Failed::Indeterminate(why) => Unconfirmed::Submit(anyhow::anyhow!(why)),
        }
    }
}

fn readable(tool: Tool) -> bool {
    matches!(tool, Tool::Claude | Tool::Codex | Tool::Agy)
}

fn unreadable(tool: Tool) -> String {
    format!(
        "{tool}'s input cannot be read, so whether it is in shell mode cannot be known; \
         nothing was typed"
    )
}

/// The whole attempt, from its first look to its last read.
const ATTEMPT: std::time::Duration = std::time::Duration::from_secs(8);
/// Between the typed text and its submit key: an Enter pressed 0.6–0.8s
/// after a harness started was seen lost, and this is past Codex's paste
/// window too.
const BEFORE_SUBMIT: std::time::Duration = std::time::Duration::from_secs(1);
const POLL: std::time::Duration = std::time::Duration::from_millis(100);
/// Past Codex's paste window, so its submit key is a key.
const CODEX_PASTE_WINDOW: std::time::Duration = std::time::Duration::from_millis(200);

/// Type `text` into an empty input, submit it once, and confirm it by the
/// harness's own record, under the lock the caller holds. With
/// `interrupt`, the tool's interrupt key goes first: to Codex always, to
/// Claude and agy only while a turn runs, since a key typed straight after
/// an idle Claude's Esc is swallowed and a second Esc soon after an idle
/// agy's opens its rewind.
///
/// Any input but an empty one, before the text or after the interrupt, is
/// left untouched. The text goes in after a space, so the one character a
/// terminal race swallows is that space. A submit key is never pressed
/// twice: once the first has gone, a draft in the input may be a person's.
///
/// One deadline bounds the whole attempt: every read, write and pause ends
/// by it, nothing is sent once it has passed, and nothing that finishes at
/// or after it counts. A write cut off by it may have landed.
async fn deliver(
    term: &impl Terminal,
    receipts: &mut impl Receipts,
    target: Target<'_>,
    text: &Admitted,
    interrupt: bool,
) -> Result<Delivered, Failed> {
    let mut attempt = Attempt {
        term,
        target,
        payload: text.as_str(),
        deadline: tokio::time::Instant::now() + ATTEMPT,
        wrote: false,
    };
    let first = attempt.look().await;
    attempt.empty(first)?;
    let marked = match attempt.within(receipts.mark()).await {
        Some(marked) => marked,
        None => Err("its record could not be read in time".into()),
    };
    if interrupt && (!matches!(target.tool, Tool::Claude | Tool::Agy) || first.busy) {
        attempt.interrupt().await?;
        let now = attempt.look().await;
        attempt.empty(now)?;
    }
    attempt
        .write(chars_argv(target.pane, &format!(" {}", text.as_str())))
        .await?;
    attempt.pause(BEFORE_SUBMIT).await;
    let submit = match (target.tool, interrupt) {
        // Tab, which Codex queues behind a running turn, where its Enter
        // would steer into it (`resume::EVIDENCE`).
        (Tool::Codex, false) => codex_queue_argv(target.pane),
        (Tool::Codex, true) => codex_submit_argv(target.pane),
        _ => enter_argv(target.pane),
    };
    attempt.write(submit).await?;
    attempt.confirm(receipts, marked).await
}

fn enter_argv(pane: &str) -> Vec<String> {
    ["action", "write", "-p", pane, "13"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// One read of the pane.
#[derive(Debug, Clone, Copy)]
struct Look {
    input: Composer,
    /// The harness's running-turn footer is on screen.
    busy: bool,
    /// agy's permission dialog covers the input, waiting for a person.
    permission: bool,
}

struct Attempt<'a, T> {
    term: &'a T,
    target: Target<'a>,
    payload: &'a str,
    deadline: tokio::time::Instant,
    /// A byte may have reached the pane.
    wrote: bool,
}

impl<T: Terminal> Attempt<'_, T> {
    fn expired(&self) -> bool {
        tokio::time::Instant::now() >= self.deadline
    }

    /// `op`'s output if it starts and finishes before the deadline.
    async fn within<F: std::future::Future>(&self, op: F) -> Option<F::Output> {
        if self.expired() {
            return None;
        }
        let out = tokio::time::timeout_at(self.deadline, op).await.ok()?;
        (!self.expired()).then_some(out)
    }

    /// Sleep `d`, or until the deadline if that comes first.
    async fn pause(&self, d: std::time::Duration) {
        tokio::time::sleep_until(self.deadline.min(tokio::time::Instant::now() + d)).await;
    }

    async fn look(&self) -> Look {
        let tool = self.target.tool;
        let Some(Some(screen)) = self.within(self.term.dump()).await else {
            return Look {
                input: Composer::Unreadable,
                busy: false,
                permission: false,
            };
        };
        Look {
            input: super::composer::composer(tool, &screen),
            busy: super::composer::turn_running(tool, &screen),
            permission: tool == Tool::Agy
                && matches!(
                    super::agy_permission::seen(&screen),
                    super::agy_permission::Seen::Permission(_)
                ),
        }
    }

    /// Whether `look` read the input as empty, and otherwise why nothing
    /// more is typed.
    fn empty(&self, look: Look) -> Result<(), Failed> {
        let what = match look.input {
            Composer::Empty => return Ok(()),
            Composer::Draft => "a draft",
            Composer::Shell => "shell mode",
            Composer::Unreadable if look.permission => {
                "covered by agy's permission dialog, which waits for a person"
            }
            Composer::Unreadable => "unreadable",
        };
        Err(if self.wrote {
            Failed::Indeterminate(format!(
                "its input then read as {what}; nothing more was typed"
            ))
        } else {
            Failed::NotSent(format!("its input reads as {what}; nothing was typed"))
        })
    }

    fn out_of_time(&self) -> Failed {
        if self.wrote {
            Failed::Indeterminate("the attempt ran out of time; nothing more was typed".into())
        } else {
            Failed::NotSent("the attempt ran out of time; nothing was typed".into())
        }
    }

    async fn write(&mut self, argv: Vec<String>) -> Result<(), Failed> {
        if self.expired() {
            return Err(self.out_of_time());
        }
        match self.within(self.term.write(argv)).await {
            Some(Ok(())) => {
                self.wrote = true;
                Ok(())
            }
            Some(Err(PaneWrite::NotStarted(why))) if !self.wrote => Err(Failed::NotSent(why)),
            Some(Err(e)) => Err(Failed::Indeterminate(e.to_string())),
            None => {
                self.wrote = true;
                Err(Failed::Indeterminate(
                    "a write did not finish within the attempt; it may have landed".into(),
                ))
            }
        }
    }

    async fn interrupt(&mut self) -> Result<(), Failed> {
        if self.expired() {
            return Err(self.out_of_time());
        }
        let key = stop_argv(self.target.pane, self.target.tool);
        match self.within(self.term.write(key)).await {
            Some(Ok(())) => {
                self.wrote = true;
                Ok(())
            }
            Some(Err(e)) => Err(Failed::Interrupt(e.to_string())),
            None => Err(Failed::Interrupt(
                "the interrupt key's write did not finish within the attempt".into(),
            )),
        }
    }

    /// Wait for the harness's record of the prompt, appended past the mark.
    /// Its absence is never answered with another key: the first may have
    /// landed with its record late.
    async fn confirm(
        &mut self,
        receipts: &mut impl Receipts,
        marked: Result<(), String>,
    ) -> Result<Delivered, Failed> {
        use super::prompt_record::{input, is_payload};
        if let Err(why) = marked {
            return Err(Failed::Indeterminate(format!(
                "submitted, but nothing can confirm it: {why}"
            )));
        }
        let tool = self.target.tool;
        loop {
            let lines = match self.within(receipts.read()).await {
                Some(read) => read.map_err(Failed::Indeterminate)?,
                None => {
                    return Err(Failed::Indeterminate(
                        "submitted, but its record could not be read in time".into(),
                    ));
                }
            };
            if lines
                .iter()
                .filter_map(|line| input(tool, line))
                .any(|got| is_payload(self.payload, &got))
            {
                return Ok(Delivered::Whole);
            }
            if self.expired() {
                return Err(Failed::Indeterminate(
                    "submitted, but the harness recorded no such prompt in time".into(),
                ));
            }
            self.pause(POLL).await;
        }
    }
}

/// Why an interrupt-then-submit did not complete, as what the caller may
/// conclude about the terminal.
#[derive(Debug)]
pub(crate) enum Unconfirmed {
    /// Nothing was sent: there was no message.
    Empty,
    /// Nothing was sent: the pane's input was not one clank may type into,
    /// or its lock could not be taken.
    Refused(String),
    /// The interrupt's delivery was not confirmed. No message was
    /// submitted, but the turn may have been interrupted.
    Interrupt(anyhow::Error),
    /// The interrupt was delivered and the message was not confirmed; some
    /// of it may have been typed.
    Submit(anyhow::Error),
}

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unconfirmed::Empty => write!(f, "an empty nudge must not interrupt the agent"),
            Unconfirmed::Refused(why) => write!(f, "refused: {why}"),
            Unconfirmed::Interrupt(e) => write!(
                f,
                "the interrupt key's delivery was not confirmed, so no message was submitted; \
                 it may still have interrupted the turn, so do not repeat it blindly — a second \
                 interrupt during a cancellation can escalate (for Grok, toward quit): {e:#}"
            ),
            Unconfirmed::Submit(e) => write!(
                f,
                "the interrupt was delivered, but the message was not confirmed (some input may \
                 already have been typed); do not resend it automatically: {e:#}"
            ),
        }
    }
}

impl std::error::Error for Unconfirmed {}

/// Type a person's `text` into `pane` and submit it the way `tool`
/// expects, with no interrupt, from synchronous code off the executor; the
/// person at the remote ordered it, and `input` carries that order.
///
/// What the screen shows does not hold it back, with one exception: an
/// input read as in shell mode is first left by the keys observed to leave
/// it, and if it cannot be left the words are not typed. `Ok` means every
/// key was handed to the terminal, not that the harness took the prompt.
///
/// PANE ONLY: nothing here reads a stored session binding. The web bridge
/// wraps this with the app-server attempt it is willing to trust; the
/// submit-sequence knowledge lives here once. Codex's terminal fallback
/// waits past its paste-burst window, then sends a kitty-protocol Enter.
pub(crate) fn say_to_pane_for_tool(
    session: &Endpoint,
    pane: &str,
    tool: Tool,
    text: &Admitted,
    input: &crate::upgrade::RemoteInput,
) -> Result<(), PaneWrite> {
    run_sync(async {
        let _lock =
            lock_pane(session, pane).map_err(|e| PaneWrite::NotStarted(format!("{e:#}")))?;
        say_on(&Zellij { session, pane }, pane, tool, text, input).await
    })
}

async fn say_on(
    term: &impl Terminal,
    pane: &str,
    tool: Tool,
    text: &Admitted,
    input: &crate::upgrade::RemoteInput,
) -> Result<(), PaneWrite> {
    let Some(argvs) = say_argvs(pane, text.as_str()) else {
        return Ok(());
    };
    let mut order = Order {
        term,
        pane,
        tool,
        wrote: false,
        _input: input,
    };
    if order.permission_dialog().await {
        return Err(PaneWrite::NotStarted(
            "agy's permission dialog is open, and words typed into it would choose its \
             options; answer its question instead; nothing was typed"
                .into(),
        ));
    }
    if order.read().await == Some(Composer::Shell) {
        order.leave_shell().await?;
    }
    for (i, mut argv) in argvs.into_iter().enumerate() {
        if i == 1 && tool == Tool::Codex {
            tokio::time::sleep(CODEX_PASTE_WINDOW).await;
            argv = codex_submit_argv(pane);
        }
        order.write(argv).await?;
    }
    Ok(())
}

/// One person's order on its way into a pane. It exists only with the
/// [`RemoteInput`](crate::upgrade::RemoteInput) that carries the order, so
/// no automatic writer can type through a screen this way; and it never
/// asks whether the input is empty, which is [`deliver`]'s rule alone.
struct Order<'a, T> {
    term: &'a T,
    pane: &'a str,
    tool: Tool,
    /// A byte of this order may have reached the pane.
    wrote: bool,
    _input: &'a crate::upgrade::RemoteInput,
}

impl<T: Terminal> Order<'_, T> {
    /// The input as one dump reads it, or `None` when no dump came; a
    /// harness with no reader is never asked for one.
    async fn read(&self) -> Option<Composer> {
        if !readable(self.tool) {
            return Some(Composer::Unreadable);
        }
        let screen = self.term.dump().await?;
        Some(super::composer::composer(self.tool, &screen))
    }

    /// Whether one dump positively shows agy's permission dialog.
    async fn permission_dialog(&self) -> bool {
        if self.tool != Tool::Agy {
            return false;
        }
        self.term.dump().await.is_some_and(|screen| {
            matches!(
                super::agy_permission::seen(&screen),
                super::agy_permission::Seen::Permission(_)
            )
        })
    }

    async fn write(&mut self, argv: Vec<String>) -> Result<(), PaneWrite> {
        match self.term.write(argv).await {
            Ok(()) => {
                self.wrote = true;
                Ok(())
            }
            Err(PaneWrite::NotStarted(why)) if !self.wrote => Err(PaneWrite::NotStarted(why)),
            Err(failed) => {
                self.wrote = true;
                Err(PaneWrite::Unknown(failed.to_string()))
            }
        }
    }

    /// Leave shell mode, round by round, until a dump positively shows the
    /// input out of it. Anything else ends the order untyped: words typed
    /// into shell mode would run as a command, and once shell mode was
    /// seen, a screen that cannot be read is no sign it was left.
    async fn leave_shell(&mut self) -> Result<(), PaneWrite> {
        let Some(keys) = shell_exit(self.tool) else {
            return Err(PaneWrite::NotStarted(format!(
                "its input reads as shell mode, and no way out of {}'s shell mode has been \
                 observed; nothing was typed",
                self.tool
            )));
        };
        for _ in 0..SHELL_EXIT_ROUNDS {
            for key in keys {
                self.write(byte_argv(self.pane, key)).await?;
            }
            match self.after_round().await {
                AfterRound::Out => return Ok(()),
                AfterRound::Shell => {}
                AfterRound::Lost(what) => {
                    return Err(PaneWrite::Unknown(format!(
                        "its input was in shell mode and, after the keys that leave it, {what}; \
                         the words were not typed"
                    )));
                }
            }
        }
        Err(PaneWrite::Unknown(format!(
            "its input still read as shell mode after {SHELL_EXIT_ROUNDS} rounds of the keys \
             that leave it; the words were not typed"
        )))
    }

    /// What the pane shows once a round of exit keys has had time to
    /// redraw: it is re-dumped until it shows the input out of shell mode or
    /// [`SHELL_EXIT_SETTLE`] passes, and then the last dump decides.
    async fn after_round(&self) -> AfterRound {
        let settled = tokio::time::Instant::now() + SHELL_EXIT_SETTLE;
        loop {
            tokio::time::sleep(POLL).await;
            let screen = self.term.dump().await;
            if screen
                .as_deref()
                .is_some_and(|screen| super::composer::out_of_shell(self.tool, screen))
            {
                return AfterRound::Out;
            }
            if tokio::time::Instant::now() < settled {
                continue;
            }
            return match screen {
                Some(screen)
                    if super::composer::composer(self.tool, &screen) == Composer::Shell =>
                {
                    AfterRound::Shell
                }
                Some(_) => AfterRound::Lost("it could not be read"),
                None => AfterRound::Lost("no dump of it came"),
            };
        }
    }
}

enum AfterRound {
    Out,
    Shell,
    Lost(&'static str),
}

/// The keys of one round out of `tool`'s shell mode: Ctrl+U empties the
/// input's line up to the cursor, and Backspace on the emptied `!` input
/// leaves the mode; on an empty ordinary input both do nothing. A command
/// over several lines loses one line a round. Observed on Claude Code
/// 2.1.353, agy 1.6.1 and Codex 0.179.0 (`shell_mode_exit` in
/// docs/harness-support.toml; tests/fixtures/shell_exit).
fn shell_exit(tool: Tool) -> Option<[&'static str; 2]> {
    match tool {
        Tool::Claude | Tool::Agy | Tool::Codex => Some(["21", "127"]),
        Tool::Grok | Tool::OpenCode => None,
    }
}

/// Enough rounds for a shell command of a few lines; a longer one is
/// reported rather than typed into.
const SHELL_EXIT_ROUNDS: usize = 4;
/// How long one round's redraw is waited for.
const SHELL_EXIT_SETTLE: std::time::Duration = std::time::Duration::from_secs(1);

/// Answer agy's permission dialog in `pane` with `answer`, for a person
/// away from it. Under the pane's lock, `authorize` must still grant the
/// write (the question's owner, binding and pane are current), and one
/// dump must show the dialog asking the call `shown` asks, with `answer`
/// on the same digit, as `now` reads a screen against agy's record; only
/// then is that one key sent. Nothing is retried, and `Ok` means the key
/// reached the terminal, not that agy took it.
pub(crate) fn answer_agy_permission(
    session: &Endpoint,
    pane: &str,
    shown: &super::agy_permission::Ask,
    answer: super::agy_permission::Answer,
    authorize: &dyn Fn() -> Result<(), String>,
    now: &dyn Fn(&str) -> Option<super::agy_permission::Ask>,
    _input: &crate::upgrade::RemoteInput,
) -> Result<(), PaneWrite> {
    run_sync(async {
        let _lock =
            lock_pane(session, pane).map_err(|e| PaneWrite::NotStarted(format!("{e:#}")))?;
        answer_agy_on(
            &Zellij { session, pane },
            pane,
            shown,
            answer,
            authorize,
            now,
        )
        .await
    })
}

async fn answer_agy_on(
    term: &impl Terminal,
    pane: &str,
    shown: &super::agy_permission::Ask,
    answer: super::agy_permission::Answer,
    authorize: &dyn Fn() -> Result<(), String>,
    now: &dyn Fn(&str) -> Option<super::agy_permission::Ask>,
) -> Result<(), PaneWrite> {
    authorize().map_err(|why| PaneWrite::NotStarted(format!("{why}; nothing was sent")))?;
    let screen = term.dump().await.ok_or_else(|| {
        PaneWrite::NotStarted("no dump of its pane came; nothing was sent".into())
    })?;
    let Some(asked) = now(&screen) else {
        return Err(PaneWrite::NotStarted(
            "agy no longer shows this permission dialog; nothing was sent".into(),
        ));
    };
    let digit = shown.digit(answer).filter(|_| shown.call().is_some());
    if asked.call() != shown.call() || asked.digit(answer) != digit {
        return Err(PaneWrite::NotStarted(
            "agy's dialog now asks something other than what was shown; nothing was sent".into(),
        ));
    }
    let digit = digit.ok_or_else(|| {
        PaneWrite::NotStarted(format!(
            "`{}` cannot be given from away from the pane; nothing was sent",
            answer.label()
        ))
    })?;
    term.write(byte_argv(pane, &super::agy_permission::key(digit)))
        .await
}

fn byte_argv(pane: &str, byte: &str) -> Vec<String> {
    ["action", "write", "-p", pane, byte]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// A failure at write `index` of one sequence. Past the first, earlier
/// writes ran, so even a write that never started leaves the pane holding
/// part of the sequence.
fn in_sequence(index: usize, failed: PaneWrite) -> PaneWrite {
    match failed {
        PaneWrite::NotStarted(why) if index == 0 => PaneWrite::NotStarted(why),
        failed => PaneWrite::Unknown(failed.to_string()),
    }
}

/// Type a user command into the pane: `!` and the line as one
/// `write-chars`, which Claude's empty input consumes as the switch to bash
/// mode, then Enter as byte 13.
///
/// The caller holds the pane's lock and has read the input as empty under
/// it; this checks nothing itself. `NotStarted` only when the first write
/// never ran.
pub(crate) async fn type_user_command(
    term: &impl Terminal,
    pane: &str,
    command: &super::user_command::request::Command,
) -> Result<(), PaneWrite> {
    let line = format!("!{}", command.line());
    let Some(argvs) = say_argvs(pane, &line) else {
        return Err(PaneWrite::NotStarted("there was nothing to type".into()));
    };
    for (index, argv) in argvs.into_iter().enumerate() {
        term.write(argv)
            .await
            .map_err(|failed| in_sequence(index, failed))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::composer::fixtures::{agy, claude, codex, codex_0_179};
    use crate::cli::prompt_record::{
        self,
        fixtures::{agy_user, claude_enqueue, claude_user, codex_user},
    };
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    /// A pane that answers dumps with `screen` and writes with `answer`,
    /// recording every write in order.
    struct Fake<A: Fn(usize) -> Result<(), PaneWrite>> {
        screen: Option<String>,
        answer: A,
        written: RefCell<Vec<Vec<String>>>,
    }

    impl<A: Fn(usize) -> Result<(), PaneWrite>> Terminal for Fake<A> {
        async fn dump(&self) -> Option<String> {
            self.screen.clone()
        }
        async fn write(&self, argv: Vec<String>) -> Result<(), PaneWrite> {
            let n = self.written.borrow().len();
            self.written.borrow_mut().push(argv);
            (self.answer)(n)
        }
    }

    fn fake(screen: Option<String>) -> Fake<impl Fn(usize) -> Result<(), PaneWrite>> {
        Fake {
            screen,
            answer: |_| Ok(()),
            written: RefCell::new(Vec::new()),
        }
    }

    /// The screen each tool shows with an empty, ordinary input. Grok and
    /// OpenCode have no readable input, so theirs is never consulted.
    fn idle(tool: Tool) -> Option<String> {
        match tool {
            Tool::Claude => Some(claude(&["❯ "])),
            Tool::Codex => Some(codex(&["› "])),
            Tool::Agy => Some(agy(&["> "])),
            Tool::Grok | Tool::OpenCode => None,
        }
    }

    fn target(tool: Tool) -> Target<'static> {
        Target {
            session: Box::leak(Box::new(Endpoint::from("s"))),
            pane: "7",
            tool,
            repo: std::path::Path::new("/nowhere"),
            label: Box::leak(Box::new(clank_core::ids::AgentLabel::parse("a").unwrap())),
        }
    }

    const ENTER: &str = "13";
    const ESC: &str = "27";
    const TAB: &str = "9";
    const KITTY_ENTER: &str = "27 91 49 51 59 49 58 49 117";
    /// What a write of text is recorded as among the keys.
    const TEXT: &str = "text";

    fn key(argv: &[String]) -> String {
        if argv[1] == "write-chars" {
            TEXT.to_string()
        } else {
            argv[4..].join(" ")
        }
    }

    /// `text` in `tool`'s input, one row a line.
    fn input(tool: Tool, text: &str) -> String {
        let glyph = match tool {
            Tool::Claude => '❯',
            Tool::Agy => '>',
            _ => '›',
        };
        let rows: Vec<String> = text
            .split('\n')
            .enumerate()
            .map(|(i, row)| match i {
                0 => format!("{glyph} {row}"),
                _ => format!("  {row}"),
            })
            .collect();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        match tool {
            Tool::Claude => claude(&rows),
            Tool::Agy => agy(&rows),
            _ => codex(&rows),
        }
    }

    /// Claude's screen while a turn runs.
    fn busy(text: &str) -> String {
        busy_in(Tool::Claude, text)
    }

    /// `text` in `tool`'s input with the footer it draws while a turn runs.
    fn busy_in(tool: Tool, text: &str) -> String {
        match tool {
            Tool::Agy => input(tool, text).replace("? for shortcuts", "esc to cancel"),
            _ => format!("✻ Thinking… (3s · esc to interrupt)\n{}", input(tool, text)),
        }
    }

    /// What a scripted pane has been sent, and when.
    struct Seen {
        writes: Vec<(Duration, Vec<String>)>,
        at: Duration,
    }

    impl Seen {
        fn count(&self, k: &str) -> usize {
            self.writes.iter().filter(|(_, a)| key(a) == k).count()
        }

        /// How long since `k` was last sent.
        fn since(&self, k: &str) -> Option<Duration> {
            let (t, _) = self.writes.iter().rev().find(|(_, a)| key(a) == k)?;
            Some(self.at - *t)
        }

        /// The text a well-behaved harness holds in its input now: the
        /// last typed, until a submit key takes it.
        fn pending(&self) -> Option<String> {
            let mut held = None;
            for (_, argv) in &self.writes {
                match key(argv).as_str() {
                    TEXT => held = Some(argv.last().unwrap().clone()),
                    ENTER | TAB | KITTY_ENTER => held = None,
                    _ => {}
                }
            }
            held
        }

        /// What a well-behaved harness has accepted: each text submitted.
        fn accepted(&self) -> Vec<String> {
            let mut held = None;
            let mut accepted = Vec::new();
            for (_, argv) in &self.writes {
                match key(argv).as_str() {
                    TEXT => held = Some(argv.last().unwrap().clone()),
                    ENTER | TAB | KITTY_ENTER => accepted.extend(held.take()),
                    _ => {}
                }
            }
            accepted
        }
    }

    type Script<T> = Box<dyn Fn(&Seen) -> T>;

    /// A pane and its agent's binding, played from scripts of what the
    /// screen shows and what the harness records, given what was sent and
    /// when. Records are appended to a real file as they fall due, and
    /// read back through `prompt_record`. A fixture of clank's sequence,
    /// not evidence of what a harness does.
    struct Harness {
        tool: Tool,
        start: tokio::time::Instant,
        written: RefCell<Vec<(Duration, Vec<String>)>>,
        screen: Script<Option<String>>,
        records: Script<Vec<String>>,
        session: Script<String>,
        answer: Box<dyn Fn(usize) -> Result<(), PaneWrite>>,
        shrink: Option<Duration>,
        /// How long each dump and write takes; `None` never answers.
        lag: Option<Duration>,
        /// How long each read of the record takes.
        read_lag: Duration,
        dir: tempfile::TempDir,
        appended: Cell<usize>,
    }

    impl Harness {
        /// A harness that shows what is typed, takes it on its submit key
        /// and records it.
        fn new(tool: Tool) -> Self {
            Harness {
                tool,
                start: tokio::time::Instant::now(),
                written: RefCell::new(Vec::new()),
                screen: Box::new(move |s| Some(input(tool, &s.pending().unwrap_or_default()))),
                records: Box::new(move |s| s.accepted().iter().map(|t| record(tool, t)).collect()),
                session: Box::new(|_| "s1".into()),
                answer: Box::new(|_| Ok(())),
                shrink: None,
                lag: Some(Duration::ZERO),
                read_lag: Duration::ZERO,
                dir: tempfile::tempdir().unwrap(),
                appended: Cell::new(0),
            }
        }

        fn screen(mut self, screen: impl Fn(&Seen) -> Option<String> + 'static) -> Self {
            self.screen = Box::new(screen);
            self
        }

        fn records(mut self, records: impl Fn(&Seen) -> Vec<String> + 'static) -> Self {
            self.records = Box::new(records);
            self
        }

        /// Lines already in the record before the attempt.
        fn before(self, lines: &[String]) -> Self {
            std::fs::write(
                self.path(),
                lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
            )
            .unwrap();
            self
        }

        fn path(&self) -> std::path::PathBuf {
            self.dir.path().join("record.jsonl")
        }

        fn seen(&self) -> Seen {
            Seen {
                writes: self.written.borrow().clone(),
                at: self.start.elapsed(),
            }
        }

        fn keys(&self) -> Vec<String> {
            self.written.borrow().iter().map(|(_, a)| key(a)).collect()
        }

        fn count_keys(&self, k: &str) -> usize {
            self.keys().iter().filter(|got| *got == k).count()
        }
    }

    fn record(tool: Tool, text: &str) -> String {
        match tool {
            Tool::Codex => codex_user(text),
            Tool::Agy => agy_user(text),
            _ => claude_user(text),
        }
    }

    impl Terminal for Harness {
        async fn dump(&self) -> Option<String> {
            self.lag().await;
            (self.screen)(&self.seen())
        }
        async fn write(&self, argv: Vec<String>) -> Result<(), PaneWrite> {
            let n = self.written.borrow().len();
            self.written.borrow_mut().push((self.start.elapsed(), argv));
            self.lag().await;
            (self.answer)(n)
        }
    }

    impl Harness {
        /// How long each terminal operation takes: `None` never answers.
        async fn lag(&self) {
            match self.lag {
                Some(lag) => tokio::time::sleep(lag).await,
                None => std::future::pending().await,
            }
        }

        /// Append the records now due, as the harness would have written
        /// them by now.
        fn sync(&self) -> Seen {
            use std::io::Write;
            let seen = self.seen();
            let due = (self.records)(&seen);
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.path())
                .unwrap();
            for line in due.iter().skip(self.appended.get()) {
                writeln!(file, "{line}").unwrap();
            }
            self.appended.set(self.appended.get().max(due.len()));
            if self.shrink.is_some_and(|at| seen.at >= at) {
                file.set_len(0).unwrap();
            }
            seen
        }
    }

    impl prompt_record::Binding for Harness {
        fn key(&self) -> Result<String, String> {
            Ok((self.session)(&self.sync()))
        }
        fn record(&self) -> Result<(String, Option<std::path::PathBuf>), String> {
            Ok(((self.session)(&self.sync()), Some(self.path())))
        }
    }

    /// `h`'s record, read through the real reader on the test's own
    /// thread, each read taking `h.read_lag`.
    struct Reading<'a> {
        h: &'a Harness,
        tail: Option<prompt_record::Tail>,
    }

    impl Receipts for Reading<'_> {
        async fn mark(&mut self) -> Result<(), String> {
            self.tail = Some(prompt_record::Tail::mark(self.h)?);
            Ok(())
        }
        async fn read(&mut self) -> Result<Vec<String>, String> {
            tokio::time::sleep(self.h.read_lag).await;
            self.tail.as_mut().expect("marked").read(self.h)
        }
    }

    fn reading(h: &Harness) -> Reading<'_> {
        Reading { h, tail: None }
    }

    /// The writer paths that type a prompt into a Claude or Codex pane.
    #[derive(Debug, Clone, Copy)]
    enum Path {
        /// Recovery's typed sends.
        Submit,
        /// Event wakes.
        Wake,
        /// `clank nudge`.
        Nudge,
    }

    const PATHS: [Path; 3] = [Path::Submit, Path::Wake, Path::Nudge];

    /// What a path's result lets its caller conclude.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Got {
        Delivered(Delivered),
        NotSent,
        Indeterminate,
    }

    impl Path {
        async fn send(self, h: &Harness, text: &str) -> Got {
            let (target, text) = (target(h.tool), Admitted::new(text));
            let unconfirmed = |r: Result<Delivered, Unconfirmed>| match r {
                Ok(d) => Got::Delivered(d),
                Err(Unconfirmed::Refused(_) | Unconfirmed::Empty) => Got::NotSent,
                Err(Unconfirmed::Interrupt(_) | Unconfirmed::Submit(_)) => Got::Indeterminate,
            };
            match self {
                Path::Submit => match submit_on(h, &mut reading(h), target, &text).await {
                    Ok(d) => Got::Delivered(d),
                    Err(PaneWrite::NotStarted(_)) => Got::NotSent,
                    Err(PaneWrite::Unknown(_)) => Got::Indeterminate,
                },
                Path::Wake => {
                    unconfirmed(interrupt_and_submit_on(h, &mut reading(h), target, &text).await)
                }
                Path::Nudge => {
                    unconfirmed(interrupt_then_type(h, &mut reading(h), target, &text).await)
                }
            }
        }

        /// `keys` after the interrupt this path sends an idle `tool`.
        fn then(self, tool: Tool, keys: &[&str]) -> Vec<String> {
            let lead = match (self, tool) {
                (Path::Submit, _) | (_, Tool::Claude | Tool::Agy) => None,
                _ => Some(ESC),
            };
            lead.iter().chain(keys).map(|k| k.to_string()).collect()
        }

        fn submit_key(self, tool: Tool) -> &'static str {
            match (tool, self) {
                (Tool::Codex, Path::Submit) => TAB,
                (Tool::Codex, _) => KITTY_ENTER,
                _ => ENTER,
            }
        }
    }

    const PAYLOAD: &str = "Experiment rules: stay inside the scratch dir";

    /// The text of every `write-chars` sent.
    fn typed(h: &Harness) -> Vec<String> {
        h.written
            .borrow()
            .iter()
            .filter(|(_, a)| key(a) == TEXT)
            .map(|(_, a)| a.last().unwrap().clone())
            .collect()
    }

    /// For every provider whose input can be read: the message after a
    /// space in one write, its own submit key once, a second after it, and
    /// the harness's record of it confirms it. An idle Claude or agy gets
    /// no interrupt key; Codex gets one on every interrupting path.
    #[tokio::test(start_paused = true)]
    async fn every_path_types_once_submits_once_and_is_confirmed_by_the_record() {
        for tool in [Tool::Claude, Tool::Codex, Tool::Agy] {
            for path in PATHS {
                let h = Harness::new(tool);
                assert_eq!(
                    path.send(&h, PAYLOAD).await,
                    Got::Delivered(Delivered::Whole),
                    "{tool:?} {path:?}"
                );
                assert_eq!(
                    h.keys(),
                    path.then(tool, &[TEXT, path.submit_key(tool)]),
                    "{tool:?} {path:?}"
                );
                assert_eq!(typed(&h), [format!(" {PAYLOAD}")], "{tool:?} {path:?}");
                let written = h.written.borrow();
                let [.., (text_at, _), (submit_at, _)] = written.as_slice() else {
                    panic!("{tool:?} {path:?}");
                };
                assert!(*submit_at - *text_at >= BEFORE_SUBMIT, "{tool:?} {path:?}");
            }
        }
    }

    /// Claude and agy get Esc only while a turn runs: busy, Esc then the
    /// text; idle, the text alone. A path that never interrupts sends no
    /// Esc either way.
    #[tokio::test(start_paused = true)]
    async fn claude_and_agy_are_interrupted_only_while_a_turn_runs() {
        for tool in [Tool::Claude, Tool::Agy] {
            for path in PATHS {
                let h = Harness::new(tool).screen(move |s| {
                    let shown = s.pending().unwrap_or_default();
                    Some(match s.count(ESC) {
                        0 => busy_in(tool, &shown),
                        _ => input(tool, &shown),
                    })
                });
                assert_eq!(
                    path.send(&h, PAYLOAD).await,
                    Got::Delivered(Delivered::Whole),
                    "{tool:?} {path:?}"
                );
                let expected: &[&str] = match path {
                    Path::Submit => &[TEXT, ENTER],
                    Path::Wake | Path::Nudge => &[ESC, TEXT, ENTER],
                };
                assert_eq!(h.keys(), expected, "{tool:?} {path:?}");
                let idle = Harness::new(tool);
                assert_eq!(
                    path.send(&idle, PAYLOAD).await,
                    Got::Delivered(Delivered::Whole)
                );
                assert_eq!(idle.keys(), [TEXT, ENTER], "{tool:?} {path:?}");
            }
        }
    }

    /// An input holding anything at all is refused untouched, before any
    /// key: a person's words, the payload itself, the payload after the
    /// space clank types, part of it, busy or idle.
    #[tokio::test(start_paused = true)]
    async fn a_non_empty_input_gets_no_write_at_all() {
        let spaced = format!(" {PAYLOAD}");
        let drafts = ["half a thought", PAYLOAD, &spaced, &PAYLOAD[1..], "x"];
        for draft in drafts {
            for tool in [Tool::Claude, Tool::Codex, Tool::Agy] {
                for running in [false, true] {
                    for path in PATHS {
                        let draft = draft.to_string();
                        let h = Harness::new(tool).screen(move |_| {
                            Some(match tool != Tool::Codex && running {
                                true => busy_in(tool, &draft),
                                false => input(tool, &draft),
                            })
                        });
                        assert_eq!(
                            path.send(&h, PAYLOAD).await,
                            Got::NotSent,
                            "{tool:?} {path:?} {running}"
                        );
                        assert!(h.keys().is_empty(), "{tool:?} {path:?} {running}");
                    }
                }
            }
        }
    }

    /// The input reads as empty before the interrupt and not after it, a
    /// draft, unreadable or shell mode: only the interrupt was sent, and
    /// the outcome is an interrupt delivered, its message unconfirmed.
    #[tokio::test(start_paused = true)]
    async fn after_an_interrupt_only_an_empty_input_is_typed_into() {
        for tool in [Tool::Claude, Tool::Codex, Tool::Agy] {
            let afters = [
                Some(input(tool, "a person's draft")),
                None,
                Some(match tool {
                    Tool::Claude => "❯ old\n╭ Allow? ╮".to_string(),
                    Tool::Agy => "\u{1b}[94m>\u{1b}[m \n never ends".to_string(),
                    _ => "› \n never ends".to_string(),
                }),
                Some(match tool {
                    Tool::Claude => claude(&["! "]),
                    Tool::Agy => agy(&["!"]),
                    _ => codex(&["› !git"]),
                }),
            ];
            for after in afters {
                for path in [Path::Wake, Path::Nudge] {
                    let shown = after.clone();
                    let h = Harness::new(tool).screen(move |s| match s.count(ESC) {
                        0 if tool != Tool::Codex => Some(busy_in(tool, "")),
                        0 => Some(input(tool, "")),
                        _ => shown.clone(),
                    });
                    let text = Admitted::new(PAYLOAD);
                    let tried = match path {
                        Path::Wake => {
                            interrupt_and_submit_on(&h, &mut reading(&h), target(tool), &text).await
                        }
                        _ => interrupt_then_type(&h, &mut reading(&h), target(tool), &text).await,
                    };
                    assert!(
                        matches!(tried, Err(Unconfirmed::Submit(_))),
                        "{tool:?} {path:?} {after:?}: {tried:?}"
                    );
                    assert_eq!(h.keys(), [ESC], "{tool:?} {path:?} {after:?}");
                }
            }
        }
    }

    /// The record holds the payload with the space clank typed, or with
    /// that space lost: either is this attempt's.
    #[tokio::test(start_paused = true)]
    async fn a_record_with_or_without_the_leading_space_confirms() {
        for keep in [true, false] {
            for path in PATHS {
                let h = Harness::new(Tool::Claude).records(move |s| {
                    s.accepted()
                        .iter()
                        .map(|t| claude_user(if keep { t } else { &t[1..] }))
                        .collect()
                });
                assert_eq!(
                    path.send(&h, PAYLOAD).await,
                    Got::Delivered(Delivered::Whole),
                    "{keep} {path:?}"
                );
            }
        }
    }

    /// A record of the payload with any character but the leading space
    /// lost confirms nothing, and nothing is sent again.
    #[tokio::test(start_paused = true)]
    async fn a_record_missing_another_character_confirms_nothing() {
        let cuts: [fn(&str) -> String; 3] = [
            |t| t[2..].to_string(),
            |t| format!(" {}", &t[2..]),
            |t| t[..t.len() - 1].to_string(),
        ];
        for cut in cuts {
            for path in PATHS {
                let h = Harness::new(Tool::Claude)
                    .records(move |s| s.accepted().iter().map(|t| claude_user(&cut(t))).collect());
                assert_eq!(path.send(&h, PAYLOAD).await, Got::Indeterminate, "{path:?}");
                assert_eq!(h.keys(), [TEXT, ENTER], "{path:?}");
            }
        }
    }

    /// The first submit key taken, its record late, and a person's draft in
    /// the input meanwhile: no second key is sent and the draft is left
    /// alone. The record arriving in time confirms; never arriving, the
    /// outcome is indeterminate.
    #[tokio::test(start_paused = true)]
    async fn a_late_record_and_a_new_draft_get_no_second_key() {
        for tool in [Tool::Claude, Tool::Codex, Tool::Agy] {
            for (late, got) in [
                (Duration::from_secs(4), Got::Delivered(Delivered::Whole)),
                (Duration::from_secs(60), Got::Indeterminate),
            ] {
                for path in PATHS {
                    let submit = path.submit_key(tool);
                    let h = Harness::new(tool)
                        .screen(move |s| {
                            Some(match s.count(submit) {
                                0 => input(tool, &s.pending().unwrap_or_default()),
                                _ => input(tool, "a person's own draft"),
                            })
                        })
                        .records(move |s| match s.since(submit) {
                            Some(t) if t >= late => {
                                s.accepted().iter().map(|t| record(tool, t)).collect()
                            }
                            _ => Vec::new(),
                        });
                    assert_eq!(path.send(&h, PAYLOAD).await, got, "{tool:?} {path:?}");
                    assert_eq!(
                        h.keys(),
                        path.then(tool, &[TEXT, submit]),
                        "{tool:?} {path:?}"
                    );
                }
            }
        }
    }

    /// The submit key lost, the text still in the input: the outcome is
    /// indeterminate and the key is not pressed again.
    #[tokio::test(start_paused = true)]
    async fn a_lost_submit_key_is_not_replayed() {
        for tool in [Tool::Claude, Tool::Codex, Tool::Agy] {
            for path in PATHS {
                let h = Harness::new(tool)
                    .screen(move |s| {
                        let typed = s.count(TEXT) > 0;
                        Some(input(tool, if typed { PAYLOAD } else { "" }))
                    })
                    .records(|_| Vec::new());
                assert_eq!(path.send(&h, PAYLOAD).await, Got::Indeterminate);
                assert_eq!(
                    h.keys(),
                    path.then(tool, &[TEXT, path.submit_key(tool)]),
                    "{tool:?} {path:?}"
                );
            }
        }
    }

    /// A record agreeing on the first line and not a later one is someone
    /// else's prompt, and nothing is sent again.
    #[tokio::test(start_paused = true)]
    async fn a_record_matching_only_the_first_line_confirms_nothing() {
        let payload = "first line\nsecond line";
        for path in PATHS {
            let h = Harness::new(Tool::Claude).records(|s| {
                s.accepted()
                    .iter()
                    .map(|_| claude_user("first line\nother"))
                    .collect()
            });
            assert_eq!(path.send(&h, payload).await, Got::Indeterminate, "{path:?}");
            assert_eq!(h.keys(), [TEXT, ENTER], "{path:?}");
        }
    }

    /// The same prompt recorded before the attempt began is not this
    /// attempt's.
    #[tokio::test(start_paused = true)]
    async fn an_identical_record_from_before_the_attempt_confirms_nothing() {
        for path in PATHS {
            let h = Harness::new(Tool::Claude)
                .before(&[claude_user(PAYLOAD), claude_enqueue(PAYLOAD)])
                .records(|_| Vec::new());
            assert_eq!(path.send(&h, PAYLOAD).await, Got::Indeterminate, "{path:?}");
            assert_eq!(h.keys(), [TEXT, ENTER], "{path:?}");
        }
    }

    /// Another prompt recorded during the attempt, a person's, is passed
    /// over and the wait goes on to this one's; alone, it confirms
    /// nothing.
    #[tokio::test(start_paused = true)]
    async fn another_prompt_recorded_meanwhile_is_skipped() {
        let h = Harness::new(Tool::Claude).records(|s| {
            let mut lines = vec![claude_user("a person's own prompt")];
            if s.since(ENTER)
                .is_some_and(|t| t >= Duration::from_millis(500))
            {
                lines.push(claude_user(PAYLOAD));
            }
            lines
        });
        assert_eq!(
            Path::Submit.send(&h, PAYLOAD).await,
            Got::Delivered(Delivered::Whole)
        );
        assert_eq!(h.keys(), [TEXT, ENTER]);
        let alone = Harness::new(Tool::Claude).records(|s| {
            s.accepted()
                .iter()
                .map(|_| claude_user("a person's own prompt"))
                .collect()
        });
        assert_eq!(Path::Submit.send(&alone, PAYLOAD).await, Got::Indeterminate);
    }

    /// Hook feedback and a compaction summary are not input, even holding
    /// the very text.
    #[tokio::test(start_paused = true)]
    async fn hook_feedback_and_a_compaction_summary_are_skipped() {
        let h = Harness::new(Tool::Claude).records(|s| {
            if s.count(ENTER) == 0 {
                return Vec::new();
            }
            ["isMeta", "isCompactSummary"]
                .map(|flag| {
                    format!(
                        r#"{{"type":"user","{flag}":true,"message":{{"content":"{PAYLOAD}"}}}}"#
                    )
                })
                .to_vec()
        });
        assert_eq!(Path::Submit.send(&h, PAYLOAD).await, Got::Indeterminate);
    }

    /// Claude's enqueue, written when it takes the prompt busy, and the
    /// user turn it becomes are one acceptance.
    #[tokio::test(start_paused = true)]
    async fn an_enqueue_and_its_user_turn_are_one_acceptance() {
        let h = Harness::new(Tool::Claude).records(|s| {
            s.accepted()
                .iter()
                .flat_map(|t| [claude_enqueue(t), claude_user(t)])
                .collect()
        });
        assert_eq!(
            Path::Submit.send(&h, PAYLOAD).await,
            Got::Delivered(Delivered::Whole)
        );
        assert_eq!(h.keys(), [TEXT, ENTER]);
    }

    /// A record that shrinks, or a binding that changes, mid-attempt: what
    /// follows cannot be attributed to it.
    #[tokio::test(start_paused = true)]
    async fn a_shrunk_record_or_a_new_binding_is_indeterminate() {
        let mut shrunk = Harness::new(Tool::Claude)
            .before(&[claude_user("earlier")])
            .records(|_| Vec::new());
        shrunk.shrink = Some(Duration::from_millis(300));
        let tried = submit_on(
            &shrunk,
            &mut reading(&shrunk),
            target(Tool::Claude),
            &Admitted::new(PAYLOAD),
        )
        .await;
        assert!(
            matches!(&tried, Err(PaneWrite::Unknown(why)) if why.contains("shrank")),
            "{tried:?}"
        );
        let mut rebound = Harness::new(Tool::Claude);
        rebound.session = Box::new(|s| if s.count(TEXT) > 0 { "s2" } else { "s1" }.to_string());
        assert_eq!(
            Path::Submit.send(&rebound, PAYLOAD).await,
            Got::Indeterminate
        );
    }

    /// How long `path` took, and what it came to, bounded well past the
    /// attempt so a send that outlives it fails rather than hangs.
    async fn timed(path: Path, h: &Harness) -> (Duration, Option<Got>) {
        let start = tokio::time::Instant::now();
        let got = tokio::time::timeout(ATTEMPT * 4, path.send(h, PAYLOAD))
            .await
            .ok();
        (start.elapsed(), got)
    }

    /// A terminal taking four seconds a read and a write: the attempt ends
    /// by its deadline, never sends its submit key, and claims nothing.
    #[tokio::test(start_paused = true)]
    async fn a_slow_terminal_never_gets_a_submit_key_past_the_deadline() {
        for tool in [Tool::Claude, Tool::Codex, Tool::Agy] {
            for path in PATHS {
                let mut h = Harness::new(tool);
                h.lag = Some(Duration::from_secs(4));
                let (took, got) = timed(path, &h).await;
                assert!(took <= ATTEMPT, "{tool:?} {path:?}: {took:?}");
                assert_eq!(got, Some(Got::Indeterminate), "{tool:?} {path:?}");
                let submit = path.submit_key(tool);
                assert!(!h.keys().contains(&submit.to_string()), "{tool:?} {path:?}");
                assert!(
                    h.written.borrow().iter().all(|(at, _)| *at < ATTEMPT),
                    "{tool:?} {path:?}"
                );
            }
        }
    }

    /// A terminal that never answers: the attempt ends at its deadline,
    /// having typed nothing.
    #[tokio::test(start_paused = true)]
    async fn an_unanswering_terminal_ends_the_attempt_at_its_deadline() {
        for path in PATHS {
            let mut h = Harness::new(Tool::Claude);
            h.lag = None;
            let (took, got) = timed(path, &h).await;
            assert_eq!(took, ATTEMPT, "{path:?}");
            assert_eq!(got, Some(Got::NotSent), "{path:?}");
            assert!(h.keys().is_empty(), "{path:?}");
        }
    }

    /// A read of the record that finishes only at the deadline confirms
    /// nothing, though it holds the prompt.
    #[tokio::test(start_paused = true)]
    async fn a_record_read_ending_at_the_deadline_confirms_nothing() {
        let mut h = Harness::new(Tool::Claude).records(|s| match s.at >= Duration::from_secs(5) {
            true => s.accepted().iter().map(|t| claude_user(t)).collect(),
            false => Vec::new(),
        });
        h.read_lag = (ATTEMPT - POLL) / 2;
        let (took, got) = timed(Path::Submit, &h).await;
        assert_eq!(took, ATTEMPT);
        assert_eq!(got, Some(Got::Indeterminate));
        assert_eq!(h.keys(), [TEXT, ENTER]);
    }

    /// Without a binding to read, nothing can confirm the prompt: the
    /// outcome is indeterminate, and nothing is sent again.
    #[tokio::test(start_paused = true)]
    async fn without_a_record_nothing_is_confirmed() {
        struct Unbound;
        impl Receipts for Unbound {
            async fn mark(&mut self) -> Result<(), String> {
                Err("it has no bound session".into())
            }
            async fn read(&mut self) -> Result<Vec<String>, String> {
                panic!("an unmarked record is not read")
            }
        }
        let h = Harness::new(Tool::Claude);
        let tried = submit_on(
            &h,
            &mut Unbound,
            target(Tool::Claude),
            &Admitted::new(PAYLOAD),
        )
        .await;
        assert!(
            matches!(&tried, Err(PaneWrite::Unknown(why)) if why.contains("no bound session")),
            "{tried:?}"
        );
        assert_eq!(h.keys(), [TEXT, ENTER]);
    }

    /// An interrupt whose delivery is UNKNOWN is not called safe to
    /// repeat, and says that no message was submitted.
    ///
    /// The transport reports a timeout after it may already have written
    /// the key as "acceptance is unknown". The earlier wording wrapped that
    /// in "it is safe to retry", producing "safe to retry: … acceptance is
    /// unknown" — and a retry can send a second interrupt into a
    /// cancellation already under way, which for Grok escalates toward quit
    /// (codex on 307bbb3).
    #[test]
    fn an_interrupt_of_unknown_delivery_promises_nothing() {
        let said = format!(
            "{:#}",
            Unconfirmed::Interrupt(anyhow::anyhow!(
                "terminal input transport timed out after 3s; acceptance is unknown; stderr: "
            ))
        );
        assert!(!said.contains("safe to retry"), "{said}");
        assert!(said.contains("no message was submitted"), "{said}");
        assert!(said.contains("do not repeat it blindly"), "{said}");
        assert!(said.contains("acceptance is unknown"), "{said}");
    }

    /// `clank nudge` into a harness whose input cannot be read is blunt:
    /// its interrupt key, the text and Enter, with only the transport to
    /// answer for them.
    #[tokio::test]
    async fn a_nudge_types_unread_only_where_the_input_cannot_be_read() {
        for (tool, interrupt) in [(Tool::OpenCode, ESC), (Tool::Grok, "3")] {
            let h = Harness::new(tool).screen(|_| None);
            assert_eq!(
                Path::Nudge.send(&h, "hello").await,
                Got::Delivered(Delivered::Unread),
                "{tool:?}"
            );
            assert_eq!(h.keys(), [interrupt, TEXT, ENTER], "{tool:?}");
        }
    }

    /// A failure writing the INTERRUPT is reported as one, and nothing
    /// follows it: an unconfirmed MESSAGE would invite a resend.
    #[tokio::test]
    async fn a_failed_interrupt_write_is_an_interrupt_failure_and_types_nothing() {
        for (tool, screen) in [
            (Tool::Claude, busy("")),
            (Tool::Codex, input(Tool::Codex, "")),
        ] {
            for path in [Path::Wake, Path::Nudge] {
                let shown = screen.clone();
                let mut h = Harness::new(tool).screen(move |_| Some(shown.clone()));
                h.answer = Box::new(|_| {
                    Err(PaneWrite::Unknown(
                        "terminal input transport timed out; acceptance is unknown".into(),
                    ))
                });
                let text = Admitted::new("hello");
                let error = match path {
                    Path::Wake => {
                        interrupt_and_submit_on(&h, &mut reading(&h), target(tool), &text).await
                    }
                    _ => interrupt_then_type(&h, &mut reading(&h), target(tool), &text).await,
                }
                .unwrap_err();
                assert_eq!(h.keys(), [ESC], "{tool:?} {path:?}: only the interrupt");
                assert!(
                    matches!(error, Unconfirmed::Interrupt(_)),
                    "{tool:?} {path:?}"
                );
            }
        }
    }

    /// A send that never started wrote nothing; one that failed after
    /// anything was written may have typed it.
    #[tokio::test(start_paused = true)]
    async fn a_failed_submit_says_whether_anything_was_written() {
        let mut first = Harness::new(Tool::Claude);
        first.answer = Box::new(|_| Err(PaneWrite::NotStarted("no zellij".into())));
        assert_eq!(Path::Submit.send(&first, "hi").await, Got::NotSent);
        let mut second = Harness::new(Tool::Claude);
        second.answer = Box::new(|n| match n {
            0 => Ok(()),
            _ => Err(PaneWrite::NotStarted("gone".into())),
        });
        assert_eq!(
            Path::Submit.send(&second, "hi").await,
            Got::Indeterminate,
            "the text was typed"
        );
    }

    /// An empty message sends no key at all: interrupting an agent to tell
    /// it nothing is worse than not nudging.
    #[tokio::test]
    async fn an_empty_message_sends_nothing() {
        for path in PATHS {
            let h = Harness::new(Tool::Claude);
            assert_eq!(path.send(&h, "").await, Got::NotSent, "{path:?}");
            assert!(h.keys().is_empty(), "{path:?}");
        }
    }

    /// The structural bytes: CR and CRLF become LF and LF stays; Tab becomes
    /// a space; ESC, other C0, DEL and C1 become U+FFFD.
    #[test]
    fn structural_bytes_are_neutralised_and_lines_kept() {
        let said = Admitted::new("a\r\nb\rc\nd\te\u{1b}[13;1:1uf\u{7}\u{7f}\u{85}g");
        assert_eq!(
            said.as_str(),
            "a\nb\nc\nd e\u{fffd}[13;1:1uf\u{fffd}\u{fffd}\u{fffd}g"
        );
        assert!(!said.as_str().contains('\r'));
    }

    /// A leading `!`, after any leading whitespace, gets `·` before it; a
    /// `!` anywhere else, or after an LF
    /// inside the message, is left as text. A neutralised control byte
    /// before a `!` is not whitespace, so nothing is added there.
    #[test]
    fn a_leading_bang_is_encoded() {
        assert_eq!(Admitted::new("!git push").as_str(), "\u{b7}!git push");
        assert_eq!(Admitted::new("  \n\t!rm").as_str(), "  \n \u{b7}!rm");
        assert_eq!(Admitted::new("\r!x").as_str(), "\n\u{b7}!x");
        assert_eq!(Admitted::new("say !this").as_str(), "say !this");
        assert_eq!(Admitted::new("line\n!two").as_str(), "line\n!two");
        assert_eq!(Admitted::new("\u{1b}!x").as_str(), "\u{fffd}!x");
    }

    /// Every ordinary sequence types the ADMITTED text: a raw `!` line and
    /// a CR handed in arrive encoded, LF kept, after the space a prompt
    /// typed by `deliver` opens with.
    #[tokio::test(start_paused = true)]
    async fn every_ordinary_sequence_types_the_admitted_text() {
        let raw = "!git push\rnext\nline";
        let expect = "\u{b7}!git push\nnext\nline";
        for (tool, path) in [(Tool::Claude, Path::Wake), (Tool::Codex, Path::Submit)] {
            let h = Harness::new(tool);
            assert_eq!(path.send(&h, raw).await, Got::Delivered(Delivered::Whole));
            let typed = h
                .written
                .borrow()
                .iter()
                .find(|(_, a)| key(a) == TEXT)
                .cloned();
            assert_eq!(
                typed.unwrap().1.last().unwrap(),
                &format!(" {expect}"),
                "{tool:?}"
            );
        }
        let say = fake(idle(Tool::Claude));
        say_on(&say, "7", Tool::Claude, &Admitted::new(raw), &person())
            .await
            .unwrap();
        assert_eq!(say.written.borrow()[0].last().unwrap(), expect);
    }

    /// Claude, Codex and agy: every automatic path is refused, writing
    /// nothing, on a shell composer, an unreadable dump, a dump that never
    /// came, and for Codex a `!` draft.
    #[tokio::test(start_paused = true)]
    async fn readable_harnesses_refuse_a_pane_not_read_as_ordinary() {
        let refused = [
            (Tool::Agy, Some(agy(&["! echo hi"]))),
            (Tool::Agy, Some(agy(&["!"]))),
            (
                Tool::Agy,
                Some("\u{1b}[94m>\u{1b}[m \n never ends".to_string()),
            ),
            (Tool::Agy, None),
            (Tool::Claude, Some(claude(&["! git push"]))),
            (Tool::Claude, Some(claude(&["! "]))),
            (Tool::Claude, Some("❯ old\n╭ Allow? ╮".to_string())),
            (Tool::Claude, None),
            (Tool::Codex, Some(codex(&["› !git"]))),
            (Tool::Codex, Some("› \n never ends".to_string())),
            (Tool::Codex, None),
        ];
        for (tool, screen) in refused {
            for path in PATHS {
                let shown = screen.clone();
                let h = Harness::new(tool).screen(move |_| shown.clone());
                assert_eq!(
                    path.send(&h, "x").await,
                    Got::NotSent,
                    "{tool:?} {screen:?}"
                );
                assert!(h.keys().is_empty(), "{tool:?} {path:?}");
            }
        }
    }

    /// Grok and OpenCode: every automatic path is refused for its tool,
    /// writing nothing and never asking for a dump it could not read.
    #[tokio::test(start_paused = true)]
    async fn grok_and_opencode_are_never_typed_into() {
        let unreadable = |why: &str| why.contains("input cannot be read");
        for tool in [Tool::Grok, Tool::OpenCode] {
            let h = Harness::new(tool).screen(|_| panic!("its input cannot be read"));
            let text = Admitted::new("x");
            let tried = interrupt_and_submit_on(&h, &mut reading(&h), target(tool), &text).await;
            assert!(
                matches!(&tried, Err(Unconfirmed::Refused(why)) if unreadable(why)),
                "{tool:?}: {tried:?}"
            );
            let tried = submit_on(&h, &mut reading(&h), target(tool), &text).await;
            assert!(
                matches!(&tried, Err(PaneWrite::NotStarted(why)) if unreadable(why)),
                "{tool:?}: {tried:?}"
            );
            assert!(h.keys().is_empty(), "{tool:?}");
        }
    }

    /// The user-command writer types `!` and the line as one write, then
    /// Enter as byte 13; a failure before anything ran is `NotStarted`,
    /// one after the text is `Unknown`.
    #[tokio::test]
    async fn the_user_command_keystrokes() {
        let command = crate::cli::user_command::request::Command::for_test("echo \"$HOME\"");
        let term = fake(None);
        type_user_command(&term, "7", &command).await.unwrap();
        let written = term.written.into_inner();
        assert_eq!(
            written,
            vec![
                say_argvs("7", "!echo \"$HOME\"").unwrap()[0].clone(),
                vec![
                    "action".into(),
                    "write".into(),
                    "-p".into(),
                    "7".into(),
                    "13".into()
                ],
            ]
        );
        let never = Fake {
            screen: None,
            answer: |_| Err(PaneWrite::NotStarted("no zellij".into())),
            written: RefCell::new(Vec::new()),
        };
        assert!(matches!(
            type_user_command(&never, "7", &command).await,
            Err(PaneWrite::NotStarted(_))
        ));
        let half = Fake {
            screen: None,
            answer: |n| match n {
                0 => Ok(()),
                _ => Err(PaneWrite::NotStarted("gone".into())),
            },
            written: RefCell::new(Vec::new()),
        };
        assert!(matches!(
            type_user_command(&half, "7", &command).await,
            Err(PaneWrite::Unknown(_))
        ));
    }

    /// The person whose order a test types.
    fn person() -> crate::upgrade::RemoteInput {
        crate::upgrade::Authority::unwatched()
            .remote_input()
            .unwrap()
    }

    async fn say(h: &Harness, text: &str) -> Result<(), PaneWrite> {
        say_on(h, "7", h.tool, &Admitted::new(text), &person()).await
    }

    const CTRL_U: &str = "21";
    const BACKSPACE: &str = "127";

    /// A screen from the shell-mode exit captures
    /// (tests/fixtures/shell_exit/CONDITIONS).
    fn shell_exit_capture(tool: Tool, name: &str) -> String {
        let dir = match tool {
            Tool::Claude => "claude",
            Tool::Agy => "agy",
            Tool::Codex => "codex",
            _ => unreachable!("no capture"),
        };
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/shell_exit/{dir}/{name}.ansi",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn model_picker() -> String {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/agy_screens/1.6.1/50-model-picker.ansi",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// The captured screens of `tool`'s shell mode, played by how many full
    /// exit rounds (Ctrl+U then Backspace) the pane has been sent: each
    /// shows what the live harness showed after that many rounds. Any other
    /// key leaves the screen where it was.
    fn leaving(tool: Tool, captured: &'static [&'static str]) -> Harness {
        Harness::new(tool).screen(move |s| {
            let keys: Vec<String> = s.writes.iter().map(|(_, a)| key(a)).collect();
            let rounds = keys
                .windows(2)
                .filter(|w| w[0] == CTRL_U && w[1] == BACKSPACE)
                .count();
            Some(shell_exit_capture(
                tool,
                captured[rounds.min(captured.len() - 1)],
            ))
        })
    }

    /// A person's order is typed and submitted, with no other key, on a
    /// screen clank cannot read (a dialog over Claude's input, Codex's
    /// input with no end, agy 1.6.1's model picker, a dump that never
    /// came), into a harness with no reader, and after a draft.
    #[tokio::test(start_paused = true)]
    async fn a_persons_order_is_typed_and_submitted_whatever_the_screen_shows() {
        let screens: Vec<(Tool, Option<String>)> = vec![
            (Tool::Claude, Some("❯ old\n╭ Allow? ╮".to_string())),
            (Tool::Claude, None),
            (Tool::Codex, Some("› \n never ends".to_string())),
            (Tool::Codex, None),
            (Tool::Agy, Some(model_picker())),
            (Tool::Agy, None),
            (Tool::Grok, None),
            (Tool::OpenCode, None),
            (Tool::Claude, Some(claude(&["❯ half a thought"]))),
            (Tool::Codex, Some(codex(&["› half a thought"]))),
            (Tool::Agy, Some(agy(&[">  half a thought"]))),
        ];
        for (tool, screen) in screens {
            let shown = screen.clone();
            let h = Harness::new(tool).screen(move |_| shown.clone());
            assert!(say(&h, "x").await.is_ok(), "{tool:?} {screen:?}");
            let submit = match tool {
                Tool::Codex => KITTY_ENTER,
                _ => ENTER,
            };
            assert_eq!(h.keys(), [TEXT, submit], "{tool:?} {screen:?}");
            assert_eq!(typed(&h), ["x"], "{tool:?} {screen:?}");
        }
    }

    /// The screens a person's order types through that the other tests do
    /// not already put to the automatic paths, an unrecognised agy 1.6.1
    /// screen and a draft, refuse every one of them, typing nothing.
    #[tokio::test(start_paused = true)]
    async fn the_automatic_paths_refuse_the_screens_a_person_types_through() {
        for (tool, screen) in [
            (Tool::Agy, model_picker()),
            (Tool::Claude, claude(&["❯ half a thought"])),
            (Tool::Codex, codex(&["› half a thought"])),
            (Tool::Agy, agy(&[">  half a thought"])),
        ] {
            for path in PATHS {
                let shown = screen.clone();
                let h = Harness::new(tool).screen(move |_| Some(shown.clone()));
                assert_eq!(path.send(&h, "x").await, Got::NotSent, "{tool:?} {path:?}");
                assert!(h.keys().is_empty(), "{tool:?} {path:?}");
            }
        }
    }

    /// Shell mode, as Claude Code 2.1.353, agy 1.6.1 and Codex 0.179.0
    /// drew it, is left before the words go in: one round of the exit keys
    /// for a one-line command, a round a line for two, and the words then
    /// typed and submitted once. An older Codex's `!` draft is left the
    /// same way.
    #[tokio::test(start_paused = true)]
    async fn a_persons_order_leaves_shell_mode_before_typing() {
        let one: &'static [&'static str] = &["bang-git", "after-exit"];
        let two: &'static [&'static str] = &[
            "bang-multiline",
            "bang-multiline-after",
            "bang-multiline-after2",
        ];
        for tool in [Tool::Claude, Tool::Agy, Tool::Codex] {
            for (captured, rounds) in [(one, 1), (two, 2)] {
                let h = leaving(tool, captured);
                assert!(say(&h, "hello").await.is_ok(), "{tool:?} {captured:?}");
                let mut keys: Vec<String> = [CTRL_U, BACKSPACE]
                    .repeat(rounds)
                    .into_iter()
                    .map(String::from)
                    .collect();
                let submit = match tool {
                    Tool::Codex => KITTY_ENTER,
                    _ => ENTER,
                };
                keys.extend([TEXT.to_string(), submit.to_string()]);
                assert_eq!(h.keys(), keys, "{tool:?} {captured:?}");
                assert_eq!(typed(&h), ["hello"], "{tool:?} {captured:?}");
            }
        }
        let h = Harness::new(Tool::Codex).screen(|s| {
            Some(match s.count(BACKSPACE) {
                0 => codex(&["› !git push"]),
                _ => codex(&["› "]),
            })
        });
        assert!(say(&h, "hello").await.is_ok());
        assert_eq!(h.keys(), [CTRL_U, BACKSPACE, TEXT, KITTY_ENTER]);
    }

    /// A shell mode still drawn after every round is reported as an order
    /// of unknown effect, its words never typed.
    #[tokio::test(start_paused = true)]
    async fn a_shell_mode_not_left_is_reported_and_never_typed_into() {
        let stuck = leaving(Tool::Claude, &["bang-git"]);
        assert!(matches!(
            say(&stuck, "hello").await,
            Err(PaneWrite::Unknown(_))
        ));
        assert_eq!(stuck.count_keys(CTRL_U), SHELL_EXIT_ROUNDS);
        assert!(typed(&stuck).is_empty());
        assert_eq!(stuck.count_keys(ENTER), 0);
    }

    /// Once shell mode was read, a screen that turns unreadable after the
    /// exit keys (agy 1.6.1's model picker, Codex 0.179's ruled input with
    /// its glyph gone, no dump at all) is no sign it was left: the order
    /// ends there as of unknown effect, with no further round and its
    /// words never typed.
    #[tokio::test(start_paused = true)]
    async fn an_input_unreadable_after_the_shell_exit_gets_nothing_typed() {
        let codex_lost = shell_exit_capture(Tool::Codex, "after-exit").replace('›', " ");
        let after: [(Tool, Option<String>); 3] = [
            (Tool::Agy, Some(model_picker())),
            (Tool::Codex, Some(codex_lost)),
            (Tool::Claude, None),
        ];
        for (tool, after) in after {
            let h = Harness::new(tool).screen(move |s| match s.count(BACKSPACE) {
                0 => Some(shell_exit_capture(tool, "bang-git")),
                _ => after.clone(),
            });
            assert!(
                matches!(say(&h, "hello").await, Err(PaneWrite::Unknown(_))),
                "{tool:?}"
            );
            assert_eq!(h.keys(), [CTRL_U, BACKSPACE], "{tool:?}");
        }
    }

    /// A Codex 0.179.0 pane whose screen is the capture `before` until the
    /// first Esc and `after` from then on, its record the default.
    fn codex_0_179_pane(before: &'static str, after: &'static str) -> Harness {
        Harness::new(Tool::Codex).screen(move |s| {
            Some(codex_0_179(match s.count(ESC) {
                0 => before,
                _ => after,
            }))
        })
    }

    /// Codex 0.179.0's empty input, as captured idle after a turn and after
    /// the Esc an interrupting path sends, or while a turn runs and after
    /// the Esc that interrupted it: every path types the message once,
    /// submits it with its own key once, and the record, written as 0.179.0
    /// writes one, confirms it.
    #[tokio::test(start_paused = true)]
    async fn codex_0_179s_empty_input_is_typed_into_and_confirmed() {
        for (before, after) in [
            ("50-idle-after-turn", "50-after-idle-esc"),
            ("50-running-empty-input", "50-after-running-esc"),
        ] {
            for path in PATHS {
                let h = codex_0_179_pane(before, after);
                assert_eq!(
                    path.send(&h, PAYLOAD).await,
                    Got::Delivered(Delivered::Whole),
                    "{before} {path:?}"
                );
                assert_eq!(
                    h.keys(),
                    path.then(Tool::Codex, &[TEXT, path.submit_key(Tool::Codex)]),
                    "{before} {path:?}"
                );
                assert_eq!(typed(&h), [format!(" {PAYLOAD}")], "{before} {path:?}");
            }
        }
    }

    /// Codex 0.179.0 screens captured with a draft, idle or while a turn
    /// runs, in shell mode, under the launch notice, with the slash menu
    /// or the model picker open, and browsing past prompts: every path is
    /// refused before any key.
    #[tokio::test(start_paused = true)]
    async fn codex_0_179s_other_inputs_get_no_write_at_all() {
        for name in [
            "50-draft-single",
            "50-running-draft",
            "120-bang-echo-hi",
            "50-launch-notice",
            "50-slash-menu",
            "50-model-picker",
            "50-browsing",
        ] {
            for path in PATHS {
                let h = codex_0_179_pane(name, name);
                assert_eq!(
                    path.send(&h, PAYLOAD).await,
                    Got::NotSent,
                    "{name} {path:?}"
                );
                assert!(h.keys().is_empty(), "{name} {path:?}");
            }
        }
    }

    /// An idle Codex 0.179.0 whose Esc lands on an input already armed by
    /// someone's Esc browses past prompts, where typed letters move and
    /// Enter rewinds: the interrupting paths send nothing after their Esc,
    /// and say so as an unconfirmed message.
    #[tokio::test(start_paused = true)]
    async fn codex_0_179_browsing_after_the_interrupt_gets_nothing_typed() {
        let text = Admitted::new(PAYLOAD);
        for path in [Path::Wake, Path::Nudge] {
            let h = codex_0_179_pane("50-after-idle-esc", "50-browsing");
            let tried = match path {
                Path::Wake => {
                    interrupt_and_submit_on(&h, &mut reading(&h), target(Tool::Codex), &text).await
                }
                _ => interrupt_then_type(&h, &mut reading(&h), target(Tool::Codex), &text).await,
            };
            assert!(
                matches!(tried, Err(Unconfirmed::Submit(_))),
                "{path:?}: {tried:?}"
            );
            assert_eq!(h.keys(), [ESC], "{path:?}");
        }
    }

    /// Typed into Codex 0.179.0's empty input and submitted, with no record
    /// of it in time: the outcome is indeterminate and nothing is sent
    /// again.
    #[tokio::test(start_paused = true)]
    async fn codex_0_179s_unrecorded_submit_is_not_replayed() {
        for path in PATHS {
            let h =
                codex_0_179_pane("50-idle-after-turn", "50-after-idle-esc").records(|_| Vec::new());
            assert_eq!(path.send(&h, PAYLOAD).await, Got::Indeterminate, "{path:?}");
            assert_eq!(
                h.keys(),
                path.then(Tool::Codex, &[TEXT, path.submit_key(Tool::Codex)]),
                "{path:?}"
            );
        }
    }

    /// An order is refused only while nothing of it ran: a failure at the
    /// shell exit's first key, or at the text where no exit was needed,
    /// keeps its class; one between the exit and the text, or between the
    /// text and its submit key, is `Unknown`, even when its own write never
    /// started.
    #[tokio::test(start_paused = true)]
    async fn an_order_is_refused_only_before_its_first_write_ran() {
        type How = fn(&str) -> PaneWrite;
        let not_started: How = |why| PaneWrite::NotStarted(why.into());
        let unknown: How = |why| PaneWrite::Unknown(why.into());
        let idle = || Harness::new(Tool::Claude);
        let shell = || leaving(Tool::Claude, &["bang-git", "after-exit"]);
        for (name, mut h, at, how, refused) in [
            ("before the text", idle(), 0, not_started, true),
            ("the text, unknown", idle(), 0, unknown, false),
            ("between text and submit", idle(), 1, not_started, false),
            ("before the exit", shell(), 0, not_started, true),
            ("the exit, unknown", shell(), 0, unknown, false),
            ("within the exit", shell(), 1, not_started, false),
            ("between exit and text", shell(), 2, not_started, false),
            ("between text and submit", shell(), 3, not_started, false),
        ] {
            h.answer = Box::new(move |n| if n == at { Err(how("gone")) } else { Ok(()) });
            let said = say(&h, "hello").await;
            assert!(said.is_err(), "{name}");
            assert_eq!(
                matches!(said, Err(PaneWrite::NotStarted(_))),
                refused,
                "{name}: {said:?}"
            );
            assert_eq!(
                h.keys().len(),
                at + 1,
                "{name}: nothing follows the failure"
            );
        }
    }

    /// Two sequences on one pane, one ordinary and one a user command, each
    /// under the pane's lock from different threads, never interleave; a
    /// different pane's lock is a different lock.
    #[test]
    fn one_panes_writers_never_interleave() {
        let dir = tempfile::tempdir().unwrap();
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        struct Logged(std::sync::Arc<std::sync::Mutex<Vec<String>>>, &'static str);
        impl Terminal for Logged {
            async fn dump(&self) -> Option<String> {
                Some(claude(&["❯ "]))
            }
            async fn write(&self, argv: Vec<String>) -> Result<(), PaneWrite> {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{}:{}", self.1, argv[1]));
                std::thread::sleep(std::time::Duration::from_millis(20));
                Ok(())
            }
        }
        let held = lock_pane_in(dir.path(), "s", "7").unwrap();
        let threads: Vec<_> = ["ordinary", "command"]
            .into_iter()
            .map(|who| {
                let (dir, log) = (dir.path().to_path_buf(), log.clone());
                std::thread::spawn(move || {
                    let _lock = lock_pane_in(&dir, "s", "7").unwrap();
                    let term = Logged(log, who);
                    run_sync(async {
                        if who == "ordinary" {
                            say_on(&term, "7", Tool::Claude, &Admitted::new("x"), &person())
                                .await
                                .unwrap();
                        } else {
                            let c = crate::cli::user_command::request::Command::for_test("ls");
                            type_user_command(&term, "7", &c).await.unwrap();
                        }
                    });
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(log.lock().unwrap().is_empty(), "both wait for the holder");
        let other = lock_pane_in(dir.path(), "s", "8");
        assert!(other.is_ok(), "another pane is not blocked");
        drop(held);
        for t in threads {
            t.join().unwrap();
        }
        let log = log.lock().unwrap().clone();
        assert_eq!(log.len(), 4, "{log:?}");
        assert_eq!(
            log[0].split(':').next(),
            log[1].split(':').next(),
            "{log:?}"
        );
        assert_eq!(
            log[2].split(':').next(),
            log[3].split(':').next(),
            "{log:?}"
        );
        assert_ne!(
            log[0].split(':').next(),
            log[2].split(':').next(),
            "{log:?}"
        );
    }

    /// A deferring writer takes a free pane and gives way to a held one,
    /// never waiting: the monitor's own writers must not block behind a user
    /// command's reservation, nor type on an authorisation made before it.
    #[test]
    fn a_deferring_writer_gives_way_to_a_held_pane() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock_pane_in(dir.path(), "s", "7").unwrap();
        assert!(
            reserve_in(dir.path(), "s", "7", Reserve::Defer)
                .unwrap()
                .is_none()
        );
        assert!(
            reserve_in(dir.path(), "s", "8", Reserve::Defer)
                .unwrap()
                .is_some()
        );
        drop(held);
        assert!(
            reserve_in(dir.path(), "s", "7", Reserve::Defer)
                .unwrap()
                .is_some()
        );
    }

    /// The monitor's own writers, recovery's typed sends (`submit_async`)
    /// and event wakes (`wake_for_events_async`), give way to a pane
    /// another writer holds, typing nothing, rather than wait.
    /// Driven through those entry points with the real runtime lock held on
    /// a test-only pane, so they return before any terminal is reached.
    #[test]
    fn the_monitors_writers_defer_on_a_reserved_pane() {
        let session = Endpoint::from(format!("clank-test-{}", std::process::id()).as_str());
        let pane = "reserved-pane";
        let held = lock_pane(&session, pane).unwrap();
        let (done, answers) = std::sync::mpsc::channel();
        let (s, p) = (session.clone(), pane.to_string());
        std::thread::spawn(move || {
            run_sync(async {
                let label = clank_core::ids::AgentLabel::parse("a").unwrap();
                let target = Target {
                    session: &s,
                    pane: &p,
                    tool: Tool::Claude,
                    repo: std::path::Path::new("/nowhere"),
                    label: &label,
                };
                let text = Admitted::new("x");
                let submitted = submit_async(target, &text).await;
                let woke = wake_for_events_async(target, &text).await;
                let _ = done.send((submitted, woke));
            })
        });
        let Ok((submitted, woke)) = answers.recv_timeout(std::time::Duration::from_secs(10)) else {
            std::mem::forget(held);
            panic!("a monitor writer waited on a reserved pane");
        };
        assert!(
            matches!(&submitted, Err(PaneWrite::NotStarted(why)) if why == RESERVED),
            "{submitted:?}"
        );
        assert!(
            matches!(&woke, Err(Unconfirmed::Refused(why)) if why == RESERVED),
            "{woke:?}"
        );
        drop(held);
        let dir = super::super::monitor::runtime_dir(rustix::process::getuid().as_raw());
        let _ = std::fs::remove_file(pane_lock_path(&dir, &lock_key(&session), pane));
    }

    /// Lock names are length-delimited: no two (session, pane) pairs alias.
    #[test]
    fn pane_lock_names_do_not_alias() {
        let dir = std::path::Path::new("/nowhere");
        assert_ne!(
            pane_lock_path(dir, "ab", "c"),
            pane_lock_path(dir, "a", "bc")
        );
        assert_eq!(pane_lock_path(dir, "s", "7"), pane_lock_path(dir, "s", "7"));
    }

    /// A write into agy's pane while its permission dialog is open types
    /// nothing and says the dialog waits for a person; any other screen
    /// clank cannot read still says only that.
    #[tokio::test(start_paused = true)]
    async fn agy_s_permission_dialog_holds_a_write_and_is_named() {
        for (screen, named) in [("120-permission-exact", true), ("50-model-picker", false)] {
            let h = Harness::new(Tool::Agy).screen(move |_| Some(agy_dialog_capture(screen)));
            let tried = submit_on(
                &h,
                &mut reading(&h),
                target(Tool::Agy),
                &Admitted::new(PAYLOAD),
            )
            .await;
            let Err(PaneWrite::NotStarted(why)) = tried else {
                panic!("{screen}: {tried:?}");
            };
            assert_eq!(
                why.contains("agy's permission dialog"),
                named,
                "{screen}: {why}"
            );
            assert!(h.keys().is_empty(), "{screen}");
        }
    }

    /// agy 1.6.1's permission-dialog captures (tests/fixtures/agy_screens/1.6.1).
    fn agy_dialog_capture(name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/agy_screens/1.6.1/{name}.ansi",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    const ASKED: &str = "clank send --to discussion -m \"the `discussion` agent\nsecond line\"";

    /// The question the exact-command capture asks, read against a record
    /// whose newest call is `ASKED` at `step`.
    fn agy_reading(step: u64) -> impl Fn(&str) -> Option<super::super::agy_permission::Ask> {
        use super::super::agy_permission::{Call, Seen, ask, seen};
        move |screen: &str| match seen(screen) {
            Seen::Permission(d) => Some(ask(
                &d,
                Some(&Call {
                    step,
                    command: ASKED.into(),
                }),
            )),
            _ => None,
        }
    }

    fn granted() -> Result<(), String> {
        Ok(())
    }

    /// The owner withdrawing its grant while the writer waited for the
    /// pane: nothing is read or sent.
    #[tokio::test(start_paused = true)]
    async fn an_agy_answer_asks_its_owner_under_the_lock_first() {
        use super::super::agy_permission::Answer;
        let h = Harness::new(Tool::Agy).screen(|_| panic!("no screen is read once refused"));
        let refused = || Err("the agent was rebound".to_string());
        let result = answer_agy_on(
            &h,
            "terminal_1",
            &agy_shown(),
            Answer::Once,
            &refused,
            &agy_reading(4),
        )
        .await;
        assert!(
            matches!(&result, Err(PaneWrite::NotStarted(why)) if why.contains("rebound")),
            "{result:?}"
        );
        assert!(h.keys().is_empty());
    }

    /// A person's words are not typed while agy's permission dialog is
    /// open, at either width: they would choose its options. The same
    /// words go into agy's ordinary input.
    #[tokio::test(start_paused = true)]
    async fn a_persons_order_is_not_typed_into_agy_s_dialog() {
        for screen in ["120-permission-exact", "50-permission-long"] {
            let h = Harness::new(Tool::Agy).screen(move |_| Some(agy_dialog_capture(screen)));
            let said = say_on(&h, "terminal_1", Tool::Agy, &Admitted::new("1"), &person()).await;
            assert!(
                matches!(&said, Err(PaneWrite::NotStarted(why)) if why.contains("permission dialog")),
                "{screen}: {said:?}"
            );
            assert!(h.keys().is_empty(), "{screen}");
        }
        let h = Harness::new(Tool::Agy)
            .screen(|_| Some(agy_dialog_capture("120-permission-after-run")));
        say_on(
            &h,
            "terminal_1",
            Tool::Agy,
            &Admitted::new("go on"),
            &person(),
        )
        .await
        .unwrap();
        assert_eq!(h.keys(), [TEXT, ENTER]);
    }

    fn agy_shown() -> super::super::agy_permission::Ask {
        agy_reading(4)(&agy_dialog_capture("120-permission-exact")).unwrap()
    }

    /// The dialog still asking what was shown, its selection where agy put
    /// it or moved by a person's arrows, takes the one digit of the answer
    /// and nothing else.
    #[tokio::test(start_paused = true)]
    async fn an_agy_answer_is_its_digit_on_the_dialog_that_was_shown() {
        use super::super::agy_permission::Answer;
        for (screen, answer, digit) in [
            ("120-permission-exact", Answer::Once, "49"),
            ("120-permission-exact", Answer::Cancel, "52"),
            ("120-permission-long-arrowed", Answer::Cancel, "52"),
        ] {
            let shown = if screen == "120-permission-exact" {
                agy_shown()
            } else {
                let long = (1..=25)
                    .map(|i| format!("line {i} of the long note"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let call = super::super::agy_permission::Call {
                    step: 1,
                    command: format!("clank send --to discussion -m \"{long}\""),
                };
                match super::super::agy_permission::seen(&agy_dialog_capture(screen)) {
                    super::super::agy_permission::Seen::Permission(d) => {
                        super::super::agy_permission::ask(&d, Some(&call))
                    }
                    other => panic!("{other:?}"),
                }
            };
            let command = shown.command.clone();
            let h = Harness::new(Tool::Agy).screen(move |_| Some(agy_dialog_capture(screen)));
            let now = move |s: &str| match super::super::agy_permission::seen(s) {
                super::super::agy_permission::Seen::Permission(d) => {
                    let step = shown_step(&command);
                    Some(super::super::agy_permission::ask(
                        &d,
                        Some(&super::super::agy_permission::Call {
                            step,
                            command: command.clone(),
                        }),
                    ))
                }
                _ => None,
            };
            answer_agy_on(&h, "terminal_1", &shown, answer, &granted, &now)
                .await
                .unwrap();
            assert_eq!(h.keys(), [digit], "{screen}");
        }
    }

    fn shown_step(command: &str) -> u64 {
        if command == ASKED { 4 } else { 1 }
    }

    /// Nothing is sent when, under the lock, the pane no longer shows what
    /// was shown: the dialog answered in the pane first, a new call asking
    /// the same command again, a different command, or no dump at all.
    #[tokio::test(start_paused = true)]
    async fn an_agy_answer_is_refused_unless_the_shown_dialog_still_asks() {
        use super::super::agy_permission::Answer;
        let shown = agy_shown();
        let cases: Vec<(Option<String>, u64)> = vec![
            (Some(agy_dialog_capture("120-permission-after-run")), 4),
            (Some(agy_dialog_capture("120-permission-exact")), 6),
            (Some(agy_dialog_capture("50-permission-compound")), 4),
            (None, 4),
        ];
        for (screen, step) in cases {
            let h = Harness::new(Tool::Agy).screen(move |_| screen.clone());
            let result = answer_agy_on(
                &h,
                "terminal_1",
                &shown,
                Answer::Once,
                &granted,
                &agy_reading(step),
            )
            .await;
            assert!(
                matches!(result, Err(PaneWrite::NotStarted(_))),
                "{result:?}"
            );
            assert!(h.keys().is_empty());
        }
    }

    /// A dialog shown refused has no key to give, and a write the transport
    /// could not confirm is reported as such, never retried.
    #[tokio::test(start_paused = true)]
    async fn an_agy_answer_is_never_guessed_or_retried() {
        use super::super::agy_permission::Answer;
        let screen = agy_dialog_capture("120-permission-exact");
        let refused = match super::super::agy_permission::seen(&screen) {
            super::super::agy_permission::Seen::Permission(d) => {
                super::super::agy_permission::ask(&d, None)
            }
            other => panic!("{other:?}"),
        };
        let unrecorded = |s: &str| match super::super::agy_permission::seen(s) {
            super::super::agy_permission::Seen::Permission(d) => {
                Some(super::super::agy_permission::ask(&d, None))
            }
            _ => None,
        };
        let h = Harness::new(Tool::Agy).screen({
            let screen = screen.clone();
            move |_| Some(screen.clone())
        });
        let result = answer_agy_on(
            &h,
            "terminal_1",
            &refused,
            Answer::Once,
            &granted,
            &unrecorded,
        )
        .await;
        assert!(
            matches!(result, Err(PaneWrite::NotStarted(_))),
            "{result:?}"
        );
        assert!(h.keys().is_empty());
        let mut h = Harness::new(Tool::Agy).screen(move |_| Some(screen.clone()));
        h.answer = Box::new(|_| Err(PaneWrite::Unknown("timed out".into())));
        let result = answer_agy_on(
            &h,
            "terminal_1",
            &agy_shown(),
            Answer::Once,
            &granted,
            &agy_reading(4),
        )
        .await;
        assert!(matches!(result, Err(PaneWrite::Unknown(_))), "{result:?}");
        assert_eq!(h.keys(), ["49"]);
    }
}
