//! The monitor's watch on agy's permission dialogs (`agy_asking`), the one
//! producer of an agy agent's asking state, with or without a remote.
//!
//! It runs on a thread of its own: listing panes and starting a pane
//! subscription are zellij calls the serve loop must not wait on, and the
//! evidence it finds goes to the loop, which records it without waiting for
//! the agent's lock (I9). Nothing polls (I10): each bound agy agent's record
//! is watched, and its pane is subscribed to only while the record waits on
//! a call not yet seen drawn. The record is written before the dialog is
//! drawn, so the subscription sees it drawn; and its first delivery is the
//! pane as it stands, so a dialog already open when the watch begins, at a
//! monitor's start, is seen too.
//!
//! Zellij announces no change to its panes, so a pane that could not be
//! subscribed to (no workspace found, no pane for the agent, a
//! subscription that kept ending) is looked for again at what moves when
//! one may have appeared: a fold, which follows an agy started in a new
//! pane binding its session, and a client attaching, which a TUI starting
//! does. The record alone cannot be waited on: a call waiting on its
//! dialog writes nothing until it is answered.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use clank_core::Tool;
use clank_core::agent_config::Session;
use clank_core::ids::AgentLabel;

use crate::cli::agy_asking::{self, Asking, Record};
use crate::cli::agy_permission::{self as permission, Call, Dialog, Seen};
use crate::cli::question_state::Observation;

/// How many times in a row a subscription that ends is started again at
/// its end while the call it waits to see drawn is the same.
const RESTARTS: u32 = 3;

/// Evidence for the loop to record, by agent.
pub(super) type Evidence = tokio::sync::mpsc::UnboundedSender<(AgentLabel, Vec<Observation>)>;

/// A pane's viewports as they change: their `zellij subscribe` JSON lines,
/// until `end` is dropped.
pub(super) struct Stream {
    pub(super) lines: Box<dyn Read + Send>,
    pub(super) end: Box<dyn Send>,
}

/// The workspace's panes, as the watch reaches them.
pub(super) trait Panes: Send {
    /// `label`'s live pane in the repo's workspace.
    fn pane(&mut self, label: &str) -> Option<String>;
    fn subscribe(&mut self, pane: &str) -> Option<Stream>;
}

/// A record's watch, which calls its wake at each change to the record.
pub(super) trait Watching: Send {
    /// Why the watch stopped hearing changes, once it has.
    fn lost(&self) -> Option<String>;
}

/// Starts a record's watch.
pub(super) type Watch = fn(&Path, Box<dyn Fn() + Send>) -> Option<Box<dyn Watching>>;

/// An agy agent bound when the fold read it.
pub(super) struct Bound {
    pub(super) author: AgentLabel,
    pub(super) agent_dir: PathBuf,
    pub(super) session: Session,
}

enum Event {
    Bound {
        bound: Vec<Bound>,
        unknown: BTreeSet<AgentLabel>,
    },
    /// A record changed. A late one from a watch since replaced only
    /// looks again at the record bound now.
    Record(AgentLabel),
    /// The workspace's panes may have moved.
    Moved,
    Viewport {
        author: AgentLabel,
        generation: u64,
        screen: String,
    },
    Ended {
        author: AgentLabel,
        generation: u64,
    },
    Stop,
}

/// The watch, owned by the monitor: dropping it ends every subscription and
/// record watch it holds.
pub(super) struct AgyDialogs {
    tx: mpsc::Sender<Event>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AgyDialogs {
    pub(super) fn start(
        cwd: PathBuf,
        home: PathBuf,
        panes: Box<dyn Panes>,
        watch: Watch,
        evidence: Evidence,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut observer = Observer::new(cwd, home, panes, watch, evidence, tx.clone());
        let thread = std::thread::Builder::new()
            .name("agy-dialogs".into())
            .spawn(move || {
                while let Ok(event) = rx.recv() {
                    if !observer.handle(event) {
                        return;
                    }
                }
            })
            .inspect_err(|e| eprintln!("monitor: agy's dialogs are not watched: {e}"))
            .ok();
        AgyDialogs { tx, thread }
    }

    /// Follow the agy agents among the fold's `observed`; those it could
    /// not read are left as they are.
    pub(super) fn bound(&self, observed: &crate::cli::recovery::Observed) {
        let bound = observed
            .facts
            .iter()
            .filter(|f| f.session.tool == Tool::Agy)
            .map(|f| Bound {
                author: f.author.clone(),
                agent_dir: f.agent_dir.clone(),
                session: f.session.clone(),
            })
            .collect();
        let _ = self.tx.send(Event::Bound {
            bound,
            unknown: observed.unknown.clone(),
        });
    }
}

impl AgyDialogs {
    /// A client attached: a TUI that started may have made the
    /// workspace's panes reachable.
    pub(super) fn attached(&self) {
        let _ = self.tx.send(Event::Moved);
    }
}

impl Drop for AgyDialogs {
    fn drop(&mut self) {
        let _ = self.tx.send(Event::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A live subscription to an agent's pane.
struct Subscribed {
    generation: u64,
    end: Option<Box<dyn Send>>,
    reader: Option<std::thread::JoinHandle<()>>,
    /// The permission dialog its latest viewport drew.
    dialog: Option<Dialog>,
}

impl Drop for Subscribed {
    fn drop(&mut self) {
        drop(self.end.take());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

struct Followed {
    session: Session,
    record: Option<PathBuf>,
    watch: Option<Box<dyn Watching>>,
    asking: Asking,
    pane: Option<Subscribed>,
    /// The call the record waits on that is not known to be asked: the
    /// pane is watched for it.
    awaited: Option<Call>,
    restarts: u32,
}

struct Observer {
    cwd: PathBuf,
    home: PathBuf,
    panes: Box<dyn Panes>,
    watch: Watch,
    evidence: Evidence,
    tx: mpsc::Sender<Event>,
    next: u64,
    agents: BTreeMap<AgentLabel, Followed>,
}

impl Observer {
    fn new(
        cwd: PathBuf,
        home: PathBuf,
        panes: Box<dyn Panes>,
        watch: Watch,
        evidence: Evidence,
        tx: mpsc::Sender<Event>,
    ) -> Self {
        Observer {
            cwd,
            home,
            panes,
            watch,
            evidence,
            tx,
            next: 0,
            agents: BTreeMap::new(),
        }
    }

    /// Whether to go on.
    fn handle(&mut self, event: Event) -> bool {
        match event {
            Event::Bound { bound, unknown } => self.bound(bound, &unknown),
            Event::Record(author) => self.record(&author),
            Event::Moved => self.retry(),
            Event::Viewport {
                author,
                generation,
                screen,
            } => self.viewport(&author, generation, &screen),
            Event::Ended { author, generation } => self.ended(&author, generation),
            Event::Stop => {
                self.agents.clear();
                return false;
            }
        }
        true
    }

    fn bound(&mut self, bound: Vec<Bound>, unknown: &BTreeSet<AgentLabel>) {
        self.agents.retain(|author, f| {
            unknown.contains(author)
                || bound
                    .iter()
                    .any(|b| b.author == *author && b.session == f.session)
        });
        for b in bound {
            let (unwatched, unobserved) = match self.agents.get(&b.author) {
                Some(f) => (
                    f.watch.is_none() && f.record.is_some(),
                    f.awaited.is_some() && f.pane.is_none(),
                ),
                None => {
                    self.follow(b);
                    continue;
                }
            };
            if unwatched {
                self.arm(&b.author);
                self.look(&b.author);
            } else if unobserved {
                self.subscribe(&b.author);
            }
        }
    }

    /// Subscribe to the pane of each agent whose record waits on a call
    /// not yet seen drawn and whose pane is not subscribed to.
    fn retry(&mut self) {
        let unobserved: Vec<AgentLabel> = self
            .agents
            .iter()
            .filter(|(_, f)| f.awaited.is_some() && f.pane.is_none())
            .map(|(author, _)| author.clone())
            .collect();
        for author in unobserved {
            self.subscribe(&author);
        }
    }

    fn follow(&mut self, b: Bound) {
        use crate::cli::recovery::{Source, record_source};
        let record = match record_source(&b.agent_dir, &b.session, &self.cwd, &self.home) {
            Some(Source::At(path)) => Some(path),
            _ => None,
        };
        let session = b.session.id.as_str();
        let held = crate::cli::question_state::load(&b.agent_dir, session)
            .map(|state| agy_asking::held(&state, session))
            .unwrap_or_default();
        self.agents.insert(
            b.author.clone(),
            Followed {
                asking: Asking::resumed(session, held),
                session: b.session,
                record,
                watch: None,
                pane: None,
                awaited: None,
                restarts: 0,
            },
        );
        self.arm(&b.author);
        self.look(&b.author);
    }

    fn arm(&mut self, author: &AgentLabel) {
        let Some(f) = self.agents.get_mut(author) else {
            return;
        };
        let Some(record) = &f.record else {
            return;
        };
        let (tx, author) = (self.tx.clone(), author.clone());
        f.watch = (self.watch)(
            record,
            Box::new(move || {
                let _ = tx.send(Event::Record(author.clone()));
            }),
        );
    }

    fn record(&mut self, author: &AgentLabel) {
        let Some(f) = self.agents.get_mut(author) else {
            return;
        };
        if let Some(why) = f.watch.as_ref().and_then(|w| w.lost()) {
            // Armed again by the next fold, never in a loop here.
            eprintln!("monitor: the watch on {author}'s agy record failed: {why}");
            f.watch = None;
        }
        self.look(author);
    }

    fn viewport(&mut self, author: &AgentLabel, generation: u64, screen: &str) {
        let Some(pane) = self
            .agents
            .get_mut(author)
            .and_then(|f| f.pane.as_mut())
            .filter(|p| p.generation == generation)
        else {
            return;
        };
        pane.dialog = match permission::seen(screen) {
            Seen::Permission(dialog) => Some(dialog),
            _ => None,
        };
        if pane.dialog.is_some() {
            self.look(author);
        }
    }

    fn ended(&mut self, author: &AgentLabel, generation: u64) {
        let Some(f) = self.agents.get_mut(author) else {
            return;
        };
        if f.pane.as_ref().is_none_or(|p| p.generation != generation) {
            return;
        }
        f.pane = None;
        if f.awaited.is_none() {
            return;
        }
        if f.restarts < RESTARTS {
            f.restarts += 1;
            self.subscribe(author);
        } else {
            eprintln!(
                "monitor: {author}'s pane subscription ended {RESTARTS} times in a row; its \
                 dialog is looked for again at the next fold or client"
            );
        }
    }

    /// Read `author`'s record against the dialog its pane last drew: the
    /// evidence that moves its questions, and whether its pane must be
    /// watched.
    fn look(&mut self, author: &AgentLabel) {
        let Some(f) = self.agents.get_mut(author) else {
            return;
        };
        let record = f
            .record
            .as_deref()
            .map_or_else(Record::default, Record::read);
        let mut evidence = f.asking.recorded(&record);
        let record = record.window();
        if let Some(dialog) = f.pane.as_ref().and_then(|p| p.dialog.as_ref()) {
            let pending = record.and_then(permission::pending_call);
            if let Some(call) = permission::ask(dialog, pending.as_ref()).call() {
                evidence.extend(f.asking.drawn(call));
            }
        }
        if !evidence.is_empty() {
            let _ = self.evidence.send((author.clone(), evidence));
        }
        let Some(record) = record else {
            return;
        };
        let awaited = permission::pending_call(record).filter(|c| f.asking.unseen(c));
        if awaited != f.awaited {
            f.awaited = awaited;
            f.restarts = 0;
        }
        match (f.awaited.is_some(), f.pane.is_some()) {
            (true, false) => self.subscribe(author),
            (false, true) => f.pane = None,
            _ => {}
        }
    }

    fn subscribe(&mut self, author: &AgentLabel) {
        let Some(f) = self.agents.get_mut(author) else {
            return;
        };
        let Some(pane) = self.panes.pane(author.as_str()) else {
            return;
        };
        let Some(stream) = self.panes.subscribe(&pane) else {
            return;
        };
        self.next += 1;
        let generation = self.next;
        let (tx, author) = (self.tx.clone(), author.clone());
        let lines = stream.lines;
        let reader = std::thread::Builder::new()
            .name("agy-dialog-pane".into())
            .spawn(move || read(lines, &pane, author, generation, tx))
            .inspect_err(|e| eprintln!("monitor: an agy pane cannot be read: {e}"))
            .ok();
        if reader.is_some() {
            f.pane = Some(Subscribed {
                generation,
                end: Some(stream.end),
                reader,
                dialog: None,
            });
        }
    }
}

/// Pass on `pane`'s viewports from `lines` until it closes or the stream
/// ends, then say it ended.
fn read(
    lines: Box<dyn Read + Send>,
    pane: &str,
    author: AgentLabel,
    generation: u64,
    tx: mpsc::Sender<Event>,
) {
    use std::io::BufRead;
    for line in std::io::BufReader::new(lines).lines() {
        let Ok(line) = line else { break };
        let Ok(ev) = serde_json::from_str::<crate::cli::web::SubscribeEvent>(&line) else {
            continue;
        };
        if ev.pane_id.as_deref() != Some(pane) {
            continue;
        }
        match (ev.event.as_str(), ev.viewport) {
            ("pane_update", Some(viewport)) => {
                let viewport = Event::Viewport {
                    author: author.clone(),
                    generation,
                    screen: viewport.join("\n"),
                };
                if tx.send(viewport).is_err() {
                    return;
                }
            }
            ("pane_closed", _) => break,
            _ => {}
        }
    }
    let _ = tx.send(Event::Ended { author, generation });
}

/// The repo's zellij workspace, found when a pane is first wanted and
/// again once it stops answering.
#[cfg_attr(test, allow(dead_code))]
pub(super) struct Workspace {
    repo: PathBuf,
    found: Option<crate::cli::web::Zellij>,
}

#[cfg_attr(test, allow(dead_code))]
impl Workspace {
    pub(super) fn of(repo: &Path) -> Self {
        Workspace {
            repo: repo.to_path_buf(),
            found: None,
        }
    }
}

impl Panes for Workspace {
    fn pane(&mut self, label: &str) -> Option<String> {
        use crate::cli::web::Panes as _;
        if self.found.is_none() {
            self.found = crate::cli::web::Zellij::find(&self.repo).ok();
        }
        let Some(table) = self.found.as_ref()?.table() else {
            self.found = None;
            return None;
        };
        table
            .into_iter()
            .find(|p| p.label == label && !p.exited)
            .map(|p| p.id)
    }

    fn subscribe(&mut self, pane: &str) -> Option<Stream> {
        use crate::cli::web::Panes as _;
        let mut child = self.found.as_ref()?.subscribe(&[pane.to_string()])?;
        let lines = child.take_stdout()?;
        Some(Stream {
            lines: Box::new(lines),
            end: Box::new(child),
        })
    }
}

/// The panes a monitor watches: its workspace's, and none for a test's
/// monitor, which must never reach a real zellij.
pub(super) fn workspace(repo: &Path) -> Box<dyn Panes> {
    #[cfg(not(test))]
    return Box::new(Workspace::of(repo));
    #[cfg(test)]
    {
        let _ = repo;
        Box::new(tests::Unreached)
    }
}

struct Kernel {
    _watcher: crate::proc_identity::tree_watch::KernelWatcher,
    fault: crate::fs_notice::Fault,
}

impl Watching for Kernel {
    fn lost(&self) -> Option<String> {
        crate::fs_notice::read(&self.fault)
    }
}

/// Watch the record at `path` with the kernel, as the remote does.
pub(super) fn kernel_watch(path: &Path, wake: Box<dyn Fn() + Send>) -> Option<Box<dyn Watching>> {
    let fault = crate::fs_notice::Fault::default();
    match crate::cli::web::watch_transcript(path, wake, fault.clone()) {
        Ok(watcher) => Some(Box::new(Kernel {
            _watcher: watcher,
            fault,
        })),
        Err(e) => {
            eprintln!("monitor: cannot watch agy's record {}: {e}", path.display());
            None
        }
    }
}

#[cfg(test)]
#[path = "agy_dialogs_tests.rs"]
mod tests;
