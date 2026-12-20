use super::*;
use crate::cli::teams_config::{AgentDescription, RosterRole};
use clank_core::SessionId;
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The panes of a test's monitor: none, and no zellij asked.
pub(super) struct Unreached;

impl Panes for Unreached {
    fn pane(&mut self, _: &str) -> Option<String> {
        None
    }
    fn subscribe(&mut self, _: &str) -> Option<Stream> {
        None
    }
}

const LABEL: &str = "ag";
const CONVERSATION: &str = "015c9604-b919-4071-bf89-2521380dafe0";
const OTHER: &str = "00000000-0000-4000-8000-000000000000";

type Writer = Arc<Mutex<Option<std::io::PipeWriter>>>;

/// What the stand-in workspace was asked, and the subscriptions it gave.
#[derive(Default)]
struct Workspace {
    pane: Option<String>,
    started: Vec<String>,
    streams: Vec<Writer>,
}

/// Subscriptions that are pipes the test writes `zellij subscribe` lines
/// into, ended by closing them.
struct Pipes(Arc<Mutex<Workspace>>);

struct Closes(Writer);

impl Drop for Closes {
    fn drop(&mut self) {
        self.0.lock().unwrap().take();
    }
}

impl Panes for Pipes {
    fn pane(&mut self, _: &str) -> Option<String> {
        self.0.lock().unwrap().pane.clone()
    }
    fn subscribe(&mut self, pane: &str) -> Option<Stream> {
        let (lines, writer) = std::io::pipe().ok()?;
        let writer = Arc::new(Mutex::new(Some(writer)));
        let mut w = self.0.lock().unwrap();
        w.started.push(pane.to_string());
        w.streams.push(writer.clone());
        Some(Stream {
            lines: Box::new(lines),
            end: Box::new(Closes(writer)),
        })
    }
}

thread_local! {
    /// The wakes of the record watches armed on this thread.
    static WAKES: RefCell<Vec<Box<dyn Fn() + Send>>> = RefCell::new(Vec::new());
    /// Every watch armed on this thread says it stopped hearing.
    static LOST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Heard;

impl Watching for Heard {
    fn lost(&self) -> Option<String> {
        LOST.get().then(|| "the stream died".to_string())
    }
}

fn heard(_: &Path, wake: Box<dyn Fn() + Send>) -> Option<Box<dyn Watching>> {
    WAKES.with(|w| w.borrow_mut().push(wake));
    Some(Box::new(Heard))
}

fn viewport(name: &str) -> Vec<String> {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/agy_screens/1.6.1/{name}.ansi",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
    .lines()
    .map(str::to_string)
    .collect()
}

fn recorded(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/agy/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn record_path(home: &Path, session: &str) -> PathBuf {
    home.join(".gemini/antigravity-cli/brain")
        .join(session)
        .join(".system_generated/logs/transcript_full.jsonl")
}

fn label() -> AgentLabel {
    AgentLabel::parse(LABEL).unwrap()
}

/// An agy agent bound to [`CONVERSATION`], whose record waits on the call
/// the exact-command capture asks about, its pane `terminal_1`, and a
/// watch driven from the test thread.
struct Fixture {
    repo: tempfile::TempDir,
    home: tempfile::TempDir,
    workspace: Arc<Mutex<Workspace>>,
    observer: Observer,
    events: mpsc::Receiver<Event>,
    evidence: tokio::sync::mpsc::UnboundedReceiver<(AgentLabel, Vec<Observation>)>,
    turns: crate::cli::turn_custody::Turns,
}

impl Fixture {
    fn new() -> Self {
        let repo = tempfile::tempdir().unwrap();
        crate::test_git::init(repo.path());
        crate::cli::agent::add_repo_roster_agent(
            repo.path(),
            &label(),
            AgentDescription {
                tool: Tool::Agy,
                launch: None,
                initial_prompt: None,
            },
            RosterRole::Master,
        )
        .unwrap();
        let home = tempfile::tempdir().unwrap();
        let workspace = Arc::new(Mutex::new(Workspace {
            pane: Some("terminal_1".into()),
            ..Default::default()
        }));
        let (tx, events) = mpsc::channel();
        let (saw, evidence) = tokio::sync::mpsc::unbounded_channel();
        let f = Fixture {
            observer: Observer::new(
                repo.path().into(),
                home.path().into(),
                Box::new(Pipes(workspace.clone())),
                heard,
                saw,
                tx,
            ),
            turns: crate::cli::turn_custody::Turns::new(repo.path().into()),
            repo,
            home,
            workspace,
            events,
            evidence,
        };
        f.bind(CONVERSATION);
        f.record(CONVERSATION, &recorded("transcript_permission_pending"));
        f
    }

    fn bind(&self, session: &str) {
        crate::agent_store::bind_session_to_agent(
            self.repo.path(),
            &label(),
            Tool::Agy,
            &SessionId::parse(session).unwrap(),
        )
        .unwrap();
    }

    fn agent_dir(&self) -> PathBuf {
        crate::agent_store::agents_root(self.repo.path()).join(LABEL)
    }

    /// The fold reads the agent as bound now.
    fn fold(&mut self) {
        let session = crate::agent_store::binding(self.repo.path(), &label())
            .unwrap()
            .unwrap();
        self.observer.handle(Event::Bound {
            bound: vec![Bound {
                author: label(),
                agent_dir: self.agent_dir(),
                session,
            }],
            unknown: BTreeSet::new(),
        });
    }

    fn record(&self, session: &str, text: &str) {
        let path = record_path(self.home.path(), session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Handle what reaches the observer until one event `until` accepts
    /// has been handled.
    fn handle_until(&mut self, until: impl Fn(&Event) -> bool) {
        loop {
            let event = self
                .events
                .recv_timeout(Duration::from_secs(5))
                .expect("an event");
            let done = until(&event);
            assert!(self.observer.handle(event));
            if done {
                return;
            }
        }
    }

    /// The newest record watch hears a change.
    fn changed(&mut self) {
        WAKES.with(|w| (w.borrow().last().expect("a watch"))());
        self.handle_until(|e| matches!(e, Event::Record(_)));
    }

    /// The newest subscription delivers `line`.
    fn deliver(&mut self, line: serde_json::Value) {
        let stream = self
            .workspace
            .lock()
            .unwrap()
            .streams
            .last()
            .unwrap()
            .clone();
        let mut writer = stream.lock().unwrap();
        let writer = writer.as_mut().expect("a live subscription");
        std::io::Write::write_all(writer, format!("{line}\n").as_bytes()).unwrap();
    }

    /// The pane draws `name`.
    fn draw(&mut self, pane: &str, name: &str) {
        self.deliver(serde_json::json!({
            "event": "pane_update", "pane_id": pane, "viewport": viewport(name),
            "is_initial": false,
        }));
        self.handle_until(|e| matches!(e, Event::Viewport { .. }));
    }

    /// The newest subscription ends, closed by zellij.
    fn close(&mut self, pane: &str) {
        self.deliver(serde_json::json!({"event": "pane_closed", "pane_id": pane}));
        self.handle_until(|e| matches!(e, Event::Ended { .. }));
    }

    /// The evidence sent since last asked, recorded as the loop records
    /// it: `asked <step>` or `over <step>`.
    fn seen(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok((author, evidence)) = self.evidence.try_recv() {
            assert_eq!(author, label());
            for o in &evidence {
                out.push(match o {
                    Observation::Asked { key, .. } => format!("asked {}", key.tool_use),
                    Observation::Result { key } => format!("over {}", key.tool_use),
                    other => panic!("{other:?}"),
                });
            }
            self.turns.record_questions(&author, evidence);
        }
        out
    }

    fn asking(&self) -> Option<String> {
        crate::cli::question_state::asking(&self.agent_dir(), CONVERSATION).map(|q| q.header)
    }

    fn started(&self) -> Vec<String> {
        self.workspace.lock().unwrap().started.clone()
    }

    /// Whether the newest subscription is still open.
    fn subscribed(&self) -> bool {
        self.workspace
            .lock()
            .unwrap()
            .streams
            .last()
            .is_some_and(|s| s.lock().unwrap().is_some())
    }
}

/// With no remote, the watch begun at the fold subscribes to the pane of
/// an agent whose record waits on a call, which alone asks nothing; the
/// dialog drawn showing that call is asking, the subscription ends, and
/// agy's record of the outcome ends the asking.
#[test]
fn a_drawn_dialog_is_asking_until_the_record_settles_it() {
    let mut f = Fixture::new();
    f.fold();
    assert_eq!(f.started(), ["terminal_1"]);
    assert!(f.seen().is_empty());
    f.draw("terminal_1", "120-permission-after-run");
    assert!(f.seen().is_empty());
    assert_eq!(f.asking(), None);
    f.draw("terminal_1", "120-permission-exact");
    assert_eq!(f.seen(), ["asked 4"]);
    assert_eq!(
        f.asking().as_deref(),
        Some("agy asks to run `clank send --to discussion -m \"the `discussion` agent`")
    );
    assert!(!f.subscribed());
    f.record(CONVERSATION, &recorded("transcript_permission_settled"));
    f.changed();
    assert_eq!(f.seen(), ["over 4"]);
    assert_eq!(f.asking(), None);
}

/// A monitor started again resumes the questions the asking state holds:
/// one still open is not looked for in the pane again and ends on its
/// record; one settled while no monitor ran ends at once.
#[test]
fn a_restarted_watch_ends_what_the_asking_state_holds() {
    let mut f = Fixture::new();
    f.fold();
    f.draw("terminal_1", "120-permission-exact");
    assert_eq!(f.seen(), ["asked 4"]);
    assert!(!f.observer.handle(Event::Stop));
    f.fold();
    assert_eq!(f.started(), ["terminal_1"]);
    assert!(f.seen().is_empty());
    assert!(f.asking().is_some());
    f.record(CONVERSATION, &recorded("transcript_permission_settled"));
    f.changed();
    assert_eq!(f.seen(), ["over 4"]);

    let mut f = Fixture::new();
    f.fold();
    f.draw("terminal_1", "120-permission-exact");
    assert_eq!(f.seen(), ["asked 4"]);
    assert!(!f.observer.handle(Event::Stop));
    f.record(CONVERSATION, &recorded("transcript_permission_settled"));
    f.fold();
    assert_eq!(f.seen(), ["over 4"]);
    assert_eq!(f.asking(), None);
}

/// A dialog drawn while the record cannot be read is not identified; the
/// record coming back identifies the dialog last drawn.
#[test]
fn a_dialog_drawn_while_its_record_is_unread_is_asked_when_it_returns() {
    let mut f = Fixture::new();
    f.fold();
    std::fs::remove_file(record_path(f.home.path(), CONVERSATION)).unwrap();
    f.draw("terminal_1", "120-permission-exact");
    assert!(f.seen().is_empty());
    f.record(CONVERSATION, &recorded("transcript_permission_pending"));
    f.changed();
    assert_eq!(f.seen(), ["asked 4"]);
}

/// Rebound to another conversation while asking, whose record waits on a
/// call too: the old watch's late events, a redraw and the end of its
/// subscription and its record settling, neither end the old question,
/// ask one in the new conversation, nor touch the new subscription.
#[test]
fn a_rebind_ends_the_old_watch_and_its_late_events_change_nothing() {
    let mut f = Fixture::new();
    f.fold();
    let old = f.observer.agents[&label()]
        .pane
        .as_ref()
        .unwrap()
        .generation;
    f.draw("terminal_1", "120-permission-exact");
    assert_eq!(f.seen(), ["asked 4"]);
    f.bind(OTHER);
    f.record(OTHER, &recorded("transcript_permission_pending"));
    f.fold();
    assert_eq!(f.started(), ["terminal_1", "terminal_1"]);
    f.observer.handle(Event::Viewport {
        author: label(),
        generation: old,
        screen: viewport("120-permission-exact").join("\n"),
    });
    f.record(CONVERSATION, &recorded("transcript_permission_settled"));
    WAKES.with(|w| (w.borrow()[0])());
    f.handle_until(|e| matches!(e, Event::Record(_)));
    assert!(f.seen().is_empty());
    assert_eq!(f.started(), ["terminal_1", "terminal_1"]);
    assert!(f.subscribed());
}

/// The fixture's record with the same command called again at step 6.
fn called_again() -> String {
    let mut lines: Vec<serde_json::Value> = recorded("transcript_permission_pending")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mut again = lines.last().unwrap().clone();
    again["step_index"] = 6.into();
    lines.push(serde_json::json!({"step_index": 5, "type": "GENERIC", "status": "DONE"}));
    lines.push(again);
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// A subscription that ends is started again at its end, looking the pane
/// up afresh, so a replaced pane is watched and the replaced one's late
/// redraw is not; after [`RESTARTS`] ends in a row it is not started at
/// its end but when something else moves, and a new call has its own
/// restarts.
#[test]
fn an_ended_subscription_is_started_again_within_its_budget() {
    let mut f = Fixture::new();
    f.fold();
    let first = f.observer.agents[&label()]
        .pane
        .as_ref()
        .unwrap()
        .generation;
    f.workspace.lock().unwrap().pane = Some("terminal_2".into());
    f.close("terminal_1");
    assert_eq!(f.started(), ["terminal_1", "terminal_2"]);
    f.observer.handle(Event::Viewport {
        author: label(),
        generation: first,
        screen: viewport("120-permission-exact").join("\n"),
    });
    assert!(f.seen().is_empty());
    for _ in 1..RESTARTS {
        f.close("terminal_2");
    }
    assert_eq!(f.started().len(), 1 + RESTARTS as usize);
    f.close("terminal_2");
    assert_eq!(f.started().len(), 1 + RESTARTS as usize);
    f.changed();
    assert_eq!(f.started().len(), 2 + RESTARTS as usize);
    f.close("terminal_2");
    assert_eq!(f.started().len(), 2 + RESTARTS as usize);
    f.record(CONVERSATION, &called_again());
    f.changed();
    assert_eq!(f.started().len(), 3 + RESTARTS as usize);
    f.close("terminal_2");
    assert_eq!(f.started().len(), 4 + RESTARTS as usize);
    f.draw("terminal_2", "120-permission-exact");
    assert_eq!(f.seen(), ["asked 6"]);
}

/// With no pane to subscribe to when the record begins to wait, the pane
/// appearing is found at the next client to attach or the next fold,
/// with no change to the record.
#[test]
fn a_pane_missing_at_first_is_found_when_a_client_attaches_or_a_fold_runs() {
    for at_fold in [false, true] {
        let mut f = Fixture::new();
        f.workspace.lock().unwrap().pane = None;
        f.fold();
        assert!(f.started().is_empty());
        f.workspace.lock().unwrap().pane = Some("terminal_1".into());
        if at_fold {
            f.fold();
        } else {
            assert!(f.observer.handle(Event::Moved));
        }
        assert_eq!(f.started(), ["terminal_1"]);
        f.draw("terminal_1", "120-permission-exact");
        assert_eq!(f.seen(), ["asked 4"]);
    }
}

/// A pane closed before its replacement exists: the restart at its end
/// finds no pane, and the replacement is found at the next fold, with no
/// change to the record.
#[test]
fn a_pane_closed_before_its_replacement_is_found_at_the_next_fold() {
    let mut f = Fixture::new();
    f.fold();
    f.workspace.lock().unwrap().pane = None;
    f.close("terminal_1");
    assert_eq!(f.started(), ["terminal_1"]);
    f.workspace.lock().unwrap().pane = Some("terminal_2".into());
    f.fold();
    assert_eq!(f.started(), ["terminal_1", "terminal_2"]);
    f.draw("terminal_2", "120-permission-exact");
    assert_eq!(f.seen(), ["asked 4"]);
}

/// A monitor started again after the call's output pushed it out of the
/// record's window settles the question the asking state held from the
/// whole record.
#[test]
fn a_restart_settles_a_held_question_behind_the_window() {
    let mut f = Fixture::new();
    f.fold();
    f.draw("terminal_1", "120-permission-exact");
    assert_eq!(f.seen(), ["asked 4"]);
    assert!(!f.observer.handle(Event::Stop));
    let mut lines: Vec<serde_json::Value> = recorded("transcript_permission_pending")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    lines.push(serde_json::json!({
        "step_index": 5, "type": "GENERIC", "status": "DONE",
        "content": "x".repeat(4 * 1024 * 1024),
    }));
    f.record(
        CONVERSATION,
        &lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    );
    f.fold();
    assert_eq!(f.seen(), ["over 4"]);
    assert_eq!(f.asking(), None);
}

/// A record watch that stops hearing is let go at the change that says
/// so and armed again by the next fold, which looks at the record.
#[test]
fn a_lost_record_watch_is_armed_again_by_the_next_fold() {
    let mut f = Fixture::new();
    f.fold();
    f.draw("terminal_1", "120-permission-exact");
    assert_eq!(f.seen(), ["asked 4"]);
    let armed = WAKES.with(|w| w.borrow().len());
    LOST.set(true);
    f.changed();
    LOST.set(false);
    assert_eq!(WAKES.with(|w| w.borrow().len()), armed);
    f.record(CONVERSATION, &recorded("transcript_permission_settled"));
    assert!(f.seen().is_empty());
    f.fold();
    assert_eq!(WAKES.with(|w| w.borrow().len()), armed + 1);
    assert_eq!(f.seen(), ["over 4"]);
}

/// An agent the fold could not read keeps its watch; one no longer bound
/// loses it; stopping ends every subscription.
#[test]
fn only_a_fold_that_reads_the_agent_unbound_ends_its_watch() {
    let mut f = Fixture::new();
    f.fold();
    f.observer.handle(Event::Bound {
        bound: Vec::new(),
        unknown: [label()].into(),
    });
    assert!(f.subscribed());
    f.observer.handle(Event::Bound {
        bound: Vec::new(),
        unknown: BTreeSet::new(),
    });
    assert!(!f.subscribed());
    f.fold();
    assert!(f.subscribed());
    assert!(!f.observer.handle(Event::Stop));
    assert!(!f.subscribed());
}

/// The watch's own thread, fed by the fold, with its record heard by the
/// kernel: the dialog asks, the record's outcome ends it, and dropping the
/// watch ends its thread.
#[test]
fn the_watch_runs_from_the_fold_to_the_evidence_on_its_own_thread() {
    let f = Fixture::new();
    let (saw, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let home = dunce::canonicalize(f.home.path()).unwrap();
    let dialogs = AgyDialogs::start(
        f.repo.path().into(),
        home,
        Box::new(Pipes(f.workspace.clone())),
        kernel_watch,
        saw,
    );
    let session = crate::agent_store::binding(f.repo.path(), &label())
        .unwrap()
        .unwrap();
    dialogs.bound(&crate::cli::recovery::Observed {
        facts: vec![crate::cli::recovery::Facts {
            author: label(),
            agent_dir: f.agent_dir(),
            session,
            auto: true,
            ledger: crate::cli::ledger::Ledger::owing_if(false),
            role: "master".into(),
            work: Vec::new(),
            blind_nudge: None,
            stall: None,
            attended: false,
            blocked_on: None,
            asking: false,
            projection: Default::default(),
        }],
        unknown: BTreeSet::new(),
    });
    let next = |evidence: &mut tokio::sync::mpsc::UnboundedReceiver<_>| {
        let (_, seen): (AgentLabel, Vec<Observation>) =
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(10), evidence.recv()).await
                })
                .expect("evidence in time")
                .unwrap();
        seen
    };
    let begun = std::time::Instant::now();
    while f.workspace.lock().unwrap().streams.is_empty() {
        assert!(begun.elapsed() < Duration::from_secs(10), "no subscription");
        std::thread::sleep(Duration::from_millis(20));
    }
    let stream = f.workspace.lock().unwrap().streams[0].clone();
    let line = serde_json::json!({
        "event": "pane_update", "pane_id": "terminal_1",
        "viewport": viewport("120-permission-exact"), "is_initial": true,
    });
    std::io::Write::write_all(
        stream.lock().unwrap().as_mut().unwrap(),
        format!("{line}\n").as_bytes(),
    )
    .unwrap();
    assert!(matches!(
        next(&mut evidence)[..],
        [Observation::Asked { .. }]
    ));
    f.record(CONVERSATION, &recorded("transcript_permission_settled"));
    assert!(matches!(
        next(&mut evidence)[..],
        [Observation::Result { .. }]
    ));
    drop(dialogs);
}
