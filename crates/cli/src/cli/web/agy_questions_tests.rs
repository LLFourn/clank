use super::*;
use crate::cli::open_zellij::{PaneMeta, PaneWrite, SubscribeChild};
use crate::cli::teams_config::{AgentDescription, RosterRole};
use clank_core::ids::{AgentLabel, SessionId};
use std::path::{Path, PathBuf};

const LABEL: &str = "ag";
const PANE: &str = "terminal_1";
const CONVERSATION: &str = "015c9604-b919-4071-bf89-2521380dafe0";

/// agy 1.6.1's captures (tests/fixtures/agy_screens/1.6.1) as a viewport.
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

/// How the stand-in pane answers: as the real one does, against the screen
/// it shows at that moment, or with a transport that cannot confirm.
#[derive(Clone, Copy, PartialEq)]
enum Transport {
    Real,
    Unconfirmed,
}

/// Something done while an answer is in flight.
type During = Box<dyn FnOnce() + Send>;

/// A pane that shows one screen at a time and records each key the
/// answer path sends it. Like the real path, it asks `authorize` and reads
/// the screen only once it holds the pane, which a test can keep it
/// waiting for, and it can run `during` after its key, before it returns.
struct Pane {
    screen: Mutex<Vec<String>>,
    keys: Mutex<Vec<String>>,
    transport: Mutex<Transport>,
    hold: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    during: Mutex<Option<During>>,
}

impl Panes for Pane {
    fn session(&self) -> &str {
        "s"
    }
    fn table(&self) -> Option<Vec<PaneMeta>> {
        None
    }
    fn subscribe(&self, _: &[String]) -> Option<SubscribeChild> {
        None
    }
    fn say(&self, _: &str, _: &str) -> Result<(), PaneWrite> {
        panic!("an agy answer types no words")
    }
    fn stop(&self, _: &str) -> Result<(), PaneWrite> {
        panic!("an agy answer sends no interrupt")
    }
    fn answer_agy(
        &self,
        pane: &str,
        label: &str,
        shown: &Ask,
        answer: Answer,
        authorize: &dyn Fn() -> Result<(), String>,
        now: &dyn Fn(&str) -> Option<Ask>,
    ) -> Result<(), PaneWrite> {
        assert_eq!(label, LABEL);
        if let Some((reached, release)) = self.hold.lock().unwrap().take() {
            reached.send(()).unwrap();
            release.recv().unwrap();
        }
        authorize().map_err(PaneWrite::NotStarted)?;
        let _ = pane;
        let screen = self.screen.lock().unwrap().join("\n");
        let asked = now(&screen).ok_or_else(|| PaneWrite::NotStarted("no dialog".into()))?;
        if asked.call() != shown.call() || asked.digit(answer) != shown.digit(answer) {
            return Err(PaneWrite::NotStarted("the dialog changed".into()));
        }
        let key = permission::key(shown.digit(answer).unwrap());
        self.keys.lock().unwrap().push(key);
        if let Some(during) = self.during.lock().unwrap().take() {
            during();
        }
        match *self.transport.lock().unwrap() {
            Transport::Real => Ok(()),
            Transport::Unconfirmed => Err(PaneWrite::Unknown("timed out".into())),
        }
    }
}

struct Fixture {
    repo: tempfile::TempDir,
    home: tempfile::TempDir,
    pane: Arc<Pane>,
    registry: Arc<Registry>,
}

fn record_path(home: &Path) -> PathBuf {
    home.join(".gemini/antigravity-cli/brain")
        .join(CONVERSATION)
        .join(".system_generated/logs/transcript_full.jsonl")
}

impl Fixture {
    /// An agy agent bound to [`CONVERSATION`], its pane listed, its record
    /// holding the call the exact-command capture asks about, the registry
    /// told what the feed learns.
    fn new() -> Self {
        let repo = tempfile::tempdir().unwrap();
        crate::test_git::init(repo.path());
        let label = AgentLabel::parse(LABEL).unwrap();
        crate::cli::agent::add_repo_roster_agent(
            repo.path(),
            &label,
            AgentDescription {
                tool: Tool::Agy,
                launch: None,
                initial_prompt: None,
            },
            RosterRole::Master,
        )
        .unwrap();
        crate::agent_store::bind_session_to_agent(
            repo.path(),
            &label,
            Tool::Agy,
            &SessionId::parse(CONVERSATION).unwrap(),
        )
        .unwrap();
        let home = tempfile::tempdir().unwrap();
        let feed = Feed::new();
        feed.panes(vec![pane_meta(PANE)]);
        let pane = Arc::new(Pane {
            screen: Mutex::new(viewport("120-permission-exact")),
            keys: Mutex::new(Vec::new()),
            transport: Mutex::new(Transport::Real),
            hold: Mutex::new(None),
            during: Mutex::new(None),
        });
        let monitor = repo.path().to_path_buf();
        let registry = Registry::with_evidence(
            repo.path().into(),
            Some(home.path().into()),
            feed,
            pane.clone(),
            Arc::new(move |request| {
                // The monitor refuses a rebound session's evidence, as it
                // should; the test reads what it recorded.
                let _ = crate::cli::monitor::question_control(&monitor, &request);
            }),
        );
        registry.watch();
        let f = Fixture {
            repo,
            home,
            pane,
            registry,
        };
        f.record(&recorded("transcript_permission_pending"));
        f
    }

    fn record(&self, text: &str) {
        let path = record_path(self.home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// agy records the outcome, and the feed's follower says so.
    fn settle(&self) {
        self.record(&recorded("transcript_permission_settled"));
        self.registry.feed.record_changed(LABEL, CONVERSATION);
    }

    /// The pane draws `name`, and the feed passes it on.
    fn show(&self, name: &str) {
        let lines = viewport(name);
        *self.pane.screen.lock().unwrap() = lines.clone();
        self.registry.on(Fed::Viewport(PANE, &lines));
    }

    fn window(&self) -> Option<Window> {
        self.registry.feed.question_window(LABEL)
    }

    fn ask(&self, label: &str) -> QuestionAnswer {
        let w = self.window().unwrap();
        let r = &w.pending[0];
        QuestionAnswer {
            agent: LABEL.into(),
            session: w.session.clone(),
            owner: w.owner.clone(),
            id: r.id.to_string(),
            turn: r.turn.clone(),
            item: r.item.clone(),
            attempt: "attempt".into(),
            answers: [(FIELD.to_string(), vec![label.to_string()])].into(),
        }
    }

    fn keys(&self) -> Vec<String> {
        self.pane.keys.lock().unwrap().clone()
    }

    fn asking(&self) -> Option<String> {
        crate::cli::question_state::asking(
            &crate::agent_store::agents_root(self.repo.path()).join(LABEL),
            CONVERSATION,
        )
        .map(|q| q.header)
    }

    fn delivery(&self) -> Delivery {
        self.window().unwrap().pending[0].delivery
    }

    fn rebind(&self) {
        crate::agent_store::bind_session_to_agent(
            self.repo.path(),
            &AgentLabel::parse(LABEL).unwrap(),
            Tool::Agy,
            &SessionId::parse(OTHER).unwrap(),
        )
        .unwrap();
    }
}

const OTHER: &str = "00000000-0000-4000-8000-000000000000";

fn pane_meta(id: &str) -> PaneMeta {
    PaneMeta {
        id: id.into(),
        label: LABEL.into(),
        columns: 120,
        rows: 45,
        exited: false,
    }
}

fn state(reply: &BrowserReply) -> String {
    serde_json::from_str::<Value>(&reply.body).unwrap()["state"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A recognised dialog whose command agy recorded is shown answerable:
/// the whole command, once and cancel as its options, the grants as text,
/// and the agent's state says it is asking, in the shape the page reads.
#[test]
fn a_recorded_dialog_is_shown_with_its_options() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let w = f.window().expect("a window");
    assert!(w.available, "{w:?}");
    assert_eq!(w.session, CONVERSATION);
    let r = &w.pending[0];
    assert_eq!(
        (r.id.clone(), r.item.as_str()),
        (Value::from(4), "agy:4:call:0")
    );
    let field = &r.question.fields[0];
    assert_eq!(
        field
            .options
            .iter()
            .map(|o| o.label.as_str())
            .collect::<Vec<_>>(),
        ["Yes, run command", "No, cancel"]
    );
    assert!(
        field.question.contains(permission_command()),
        "{}",
        field.question
    );
    assert!(field.question.contains("In the terminal only:"));
    let mut page = serde_json::to_value(&w).unwrap();
    page["owner"] = "agy:epoch:0".into();
    let browser: Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/tests/browser/agy_window.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(page, browser, "the browser check's window is this one");
    assert_eq!(page["pending"][0]["question"]["provider"], "agy");
    assert_eq!(page["pending"][0]["id"], "4");
    assert_eq!(
        f.asking().as_deref(),
        Some("agy asks to run `clank send --to discussion -m \"the `discussion` agent`")
    );
}

fn permission_command() -> &'static str {
    "clank send --to discussion -m \"the `discussion` agent\nsecond line\""
}

/// Without agy's record of the call, a folded command is shown as drawn
/// and refused, saying why; a dialog clank cannot read is shown refused.
#[test]
fn what_the_record_does_not_establish_is_shown_refused() {
    let f = Fixture::new();
    f.record("");
    f.show("50-permission-long");
    let w = f.window().unwrap();
    assert!(!w.available);
    assert_eq!(w.reason.as_deref(), Some(permission::UNRECORDED));
    assert!(w.pending[0].question.fields[0].options.is_empty());
    assert!(
        w.pending[0].question.fields[0]
            .question
            .contains("line 4 of the long note")
    );
    assert_eq!(f.asking(), None);
    let refused = block_on(f.registry.answer(f.ask("Yes, run command")));
    assert_eq!(state(&refused), "unavailable");
    f.show("50-trust-dialog");
    let w = f.window().unwrap();
    assert!(!w.available);
    assert!(
        w.pending[0].question.fields[0]
            .question
            .contains("Do you trust")
    );
    assert!(f.keys().is_empty());
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

/// An answer sends its one digit and is Submitted. The dialog going away
/// is not acceptance; agy's record of the command running, told by the
/// record's change with no redraw after it, makes it Answered and ends the
/// asking state.
#[test]
fn a_result_after_the_last_redraw_settles_the_answer() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let reply = block_on(f.registry.answer(f.ask("Yes, run command")));
    assert_eq!(state(&reply), "submitted", "{}", reply.body);
    assert_eq!(f.keys(), ["49"]);
    f.show("120-permission-after-run");
    assert_eq!(f.delivery(), Delivery::Submitted);
    assert!(f.asking().is_some());
    f.settle();
    assert_eq!(f.delivery(), Delivery::Answered);
    assert_eq!(f.asking(), None);
}

/// agy's record arriving while the key's transport has not yet returned
/// settles it, and the transport's later word does not undo that.
#[test]
fn a_result_before_the_transport_returns_stays_settled() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let registry = f.registry.clone();
    let path = record_path(f.home.path());
    *f.pane.during.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(path, recorded("transcript_permission_settled")).unwrap();
        registry.on(Fed::Record {
            agent: LABEL,
            session: CONVERSATION,
        });
    }));
    assert_eq!(
        state(&block_on(f.registry.answer(f.ask("Yes, run command")))),
        "submitted"
    );
    assert_eq!(f.delivery(), Delivery::Answered);
    let f2 = Fixture::new();
    f2.show("120-permission-exact");
    *f2.pane.transport.lock().unwrap() = Transport::Unconfirmed;
    let registry = f2.registry.clone();
    let path = record_path(f2.home.path());
    *f2.pane.during.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(path, recorded("transcript_permission_settled")).unwrap();
        registry.on(Fed::Record {
            agent: LABEL,
            session: CONVERSATION,
        });
    }));
    block_on(f2.registry.answer(f2.ask("No, cancel")));
    assert_eq!(f2.delivery(), Delivery::Local);
}

/// agy recording an outcome other than the answer sent says someone else
/// answered first.
#[test]
fn another_outcome_is_a_local_answer() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let reply = block_on(f.registry.answer(f.ask("No, cancel")));
    assert_eq!(state(&reply), "submitted");
    assert_eq!(f.keys(), ["52"]);
    f.settle();
    assert_eq!(f.delivery(), Delivery::Local);
}

/// A second click on the same question sends nothing.
#[test]
fn a_duplicate_click_sends_once() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let ask = f.ask("Yes, run command");
    assert_eq!(
        state(&block_on(f.registry.answer(ask.clone()))),
        "submitted"
    );
    assert_eq!(state(&block_on(f.registry.answer(ask))), "unknown");
    assert_eq!(f.keys(), ["49"]);
}

/// A key the transport could not confirm is Unknown and never sent again.
#[test]
fn an_unconfirmed_delivery_is_unknown_and_not_replayed() {
    let f = Fixture::new();
    *f.pane.transport.lock().unwrap() = Transport::Unconfirmed;
    f.show("120-permission-exact");
    let ask = f.ask("Yes, run command");
    let reply = block_on(f.registry.answer(ask.clone()));
    assert_eq!(reply.status, clank_web::request::OUTCOME_UNKNOWN);
    assert_eq!(f.delivery(), Delivery::Unknown);
    *f.pane.transport.lock().unwrap() = Transport::Real;
    assert_eq!(state(&block_on(f.registry.answer(ask))), "unknown");
    f.show("120-permission-exact");
    assert_eq!(f.delivery(), Delivery::Unknown);
    assert_eq!(f.keys(), ["49"]);
}

/// The pane resized 120 to 50 and back while the question is pending, and
/// again after an unconfirmed answer: the same question throughout, by
/// owner and id, still asking in the monitor's state, and the fence holds.
#[test]
fn a_resize_is_presentation_and_keeps_the_question() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let first = f.ask("Yes, run command");
    for name in ["50-permission-exact", "120-permission-exact"] {
        f.show(name);
        let w = f.window().unwrap();
        assert_eq!(
            (w.owner.as_str(), w.available),
            (first.owner.as_str(), true),
            "{name}"
        );
        assert!(f.asking().is_some(), "{name}");
    }
    *f.pane.transport.lock().unwrap() = Transport::Unconfirmed;
    block_on(f.registry.answer(first.clone()));
    assert_eq!(f.delivery(), Delivery::Unknown);
    *f.pane.transport.lock().unwrap() = Transport::Real;
    for name in ["50-permission-exact", "120-permission-exact"] {
        f.show(name);
        assert_eq!(f.window().unwrap().owner, first.owner, "{name}");
        assert_eq!(f.delivery(), Delivery::Unknown, "{name}");
        assert!(f.asking().is_some(), "{name}");
        assert_eq!(
            state(&block_on(f.registry.answer(f.ask("No, cancel")))),
            "unknown"
        );
    }
    assert_eq!(f.keys(), ["49"]);
}

/// A dialog drawn without what identifies it (its record unread a
/// moment) is presentation too: the question stays, refused, and asking.
#[test]
fn an_unidentified_redraw_keeps_the_question_refused() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let owner = f.window().unwrap().owner;
    f.record("");
    f.show("120-permission-exact");
    let w = f.window().unwrap();
    assert_eq!(w.owner, owner);
    assert!(!w.available);
    assert!(f.asking().is_some());
    f.record(&recorded("transcript_permission_pending"));
    f.show("120-permission-exact");
    let w = f.window().unwrap();
    assert_eq!((w.owner, w.available), (owner, true));
}

/// Answered in the pane first: the dialog gone hides the question and
/// refuses the answer meant for it, unsent, but only agy's record ends it.
#[test]
fn a_dialog_answered_locally_first_takes_no_remote_answer() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let ask = f.ask("Yes, run command");
    f.show("120-permission-after-run");
    let w = f.window().unwrap();
    assert!(!w.available && !w.covers_input);
    assert!(f.asking().is_some());
    assert_eq!(state(&block_on(f.registry.answer(ask))), "unavailable");
    assert!(f.keys().is_empty());
    f.settle();
    assert!(f.window().is_none());
    assert_eq!(f.asking(), None);
}

/// The pane answered locally between the page's click and the key: the
/// answer path's own look under the lock finds a different screen and
/// sends nothing, and the question can still be answered once the dialog
/// is back as it was.
#[test]
fn concurrent_local_input_stops_the_key() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let ask = f.ask("Yes, run command");
    *f.pane.screen.lock().unwrap() = viewport("120-permission-after-run");
    assert_eq!(state(&block_on(f.registry.answer(ask.clone()))), "stale");
    assert!(f.keys().is_empty());
    *f.pane.screen.lock().unwrap() = viewport("120-permission-exact");
    assert_eq!(state(&block_on(f.registry.answer(ask))), "submitted");
    assert_eq!(f.keys(), ["49"]);
}

/// The same command asked again by a new call is a new question: the old
/// one's answer is refused, and the new one names its own step.
#[test]
fn a_replacement_question_with_the_same_text_is_a_new_question() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let old = f.ask("Yes, run command");
    let mut lines: Vec<Value> = recorded("transcript_permission_pending")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mut again = lines.last().unwrap().clone();
    again["step_index"] = 6.into();
    lines.push(serde_json::json!({"step_index": 5, "type": "GENERIC", "status": "DONE"}));
    lines.push(again);
    f.record(
        &lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    );
    f.show("120-permission-exact");
    let w = f.window().unwrap();
    assert_eq!(w.pending[0].id, Value::from(6));
    assert_ne!(w.owner, old.owner);
    assert_eq!(state(&block_on(f.registry.answer(old))), "stale");
    assert!(f.keys().is_empty());
    assert_eq!(
        state(&block_on(f.registry.answer(f.ask("No, cancel")))),
        "submitted"
    );
    assert_eq!(f.keys(), ["52"]);
}

/// Rebinding the agent between showing and answering refuses the answer,
/// and reconciling withdraws the question.
#[test]
fn a_rebind_refuses_the_answer_and_withdraws_the_question() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let ask = f.ask("Yes, run command");
    f.rebind();
    assert_eq!(state(&block_on(f.registry.answer(ask))), "stale");
    assert!(f.keys().is_empty());
    f.registry.reconcile();
    assert!(f.window().is_none());
}

/// The writer waits for the pane; the agent is rebound meanwhile. What
/// emits the key asks again once it holds the pane, and sends nothing.
#[test]
fn a_rebind_while_the_writer_waits_sends_nothing() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    *f.pane.hold.lock().unwrap() = Some((reached_tx, release_rx));
    let registry = f.registry.clone();
    let ask = f.ask("Yes, run command");
    let writer = std::thread::spawn(move || block_on(registry.answer(ask)));
    reached.recv().unwrap();
    f.rebind();
    release.send(()).unwrap();
    let reply = writer.join().unwrap();
    assert_eq!(state(&reply), "stale", "{}", reply.body);
    assert!(f.keys().is_empty());
}

/// A stopping remote authorizes nothing, even for an answer already on
/// its way to the pane.
#[test]
fn a_stopped_registry_authorizes_nothing() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let (reached_tx, reached) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    *f.pane.hold.lock().unwrap() = Some((reached_tx, release_rx));
    let registry = f.registry.clone();
    let ask = f.ask("Yes, run command");
    let writer = std::thread::spawn(move || block_on(registry.answer(ask)));
    reached.recv().unwrap();
    f.registry.stop();
    release.send(()).unwrap();
    assert_eq!(state(&writer.join().unwrap()), "stale");
    assert!(f.keys().is_empty());
    let w = f.window().unwrap();
    assert!(!w.available && !w.covers_input);
}

/// The pane closing, or pane updates stopping, hide the question: it
/// cannot be answered until a viewport shows the dialog again.
#[test]
fn a_closed_pane_or_lost_observation_hides_the_question() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let ask = f.ask("Yes, run command");
    f.registry.feed.panes(vec![]);
    assert!(!f.window().unwrap().available);
    assert_eq!(
        state(&block_on(f.registry.answer(ask.clone()))),
        "unavailable"
    );
    f.registry.feed.panes(vec![pane_meta(PANE)]);
    f.show("120-permission-exact");
    assert!(f.window().unwrap().available);
    f.registry
        .feed
        .stalled(Some("the subscription ended".into()));
    assert!(!f.window().unwrap().available);
    assert_eq!(state(&block_on(f.registry.answer(ask))), "unavailable");
    assert!(f.keys().is_empty());
}

/// Only an offered answer is sent.
#[test]
fn an_answer_not_offered_is_invalid() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let grant = "Yes, and always allow in this conversation for commands that start with 'x'";
    assert_eq!(state(&block_on(f.registry.answer(f.ask(grant)))), "invalid");
    assert!(f.keys().is_empty());
}

/// Each part of the shown request must match: another owner, session,
/// id, turn or item is a different question, and nothing is sent.
#[test]
fn every_part_of_the_request_must_match() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let good = f.ask("Yes, run command");
    let forged: [fn(&mut QuestionAnswer); 5] = [
        |a| a.owner.push('x'),
        |a| a.session = "00000000-0000-4000-8000-000000000000".into(),
        |a| a.id = "5".into(),
        |a| a.turn.push('x'),
        |a| a.item = "agy:5:call:0".into(),
    ];
    for forge in forged {
        let mut ask = good.clone();
        forge(&mut ask);
        assert_eq!(state(&block_on(f.registry.answer(ask))), "stale");
    }
    assert!(f.keys().is_empty());
    assert_eq!(state(&block_on(f.registry.answer(good))), "submitted");
}

/// A pane that is no longer the agent's hides its question; the same
/// call's dialog drawn in the agent's new pane is the same question again.
#[test]
fn a_pane_that_changed_hands_takes_no_answer() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let ask = f.ask("Yes, run command");
    f.registry.feed.panes(vec![pane_meta("terminal_2")]);
    assert_eq!(
        state(&block_on(f.registry.answer(ask.clone()))),
        "unavailable"
    );
    assert!(f.keys().is_empty());
    let lines = viewport("120-permission-exact");
    f.registry.on(Fed::Viewport("terminal_2", &lines));
    assert_eq!(f.window().unwrap().owner, ask.owner);
}

/// The agent rebound while its dialog shows: the next viewport withdraws
/// the old question before anything else.
#[test]
fn a_rebind_seen_with_the_next_viewport_withdraws_the_question() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let old = f.window().unwrap().owner;
    let other = "00000000-0000-4000-8000-000000000000";
    crate::agent_store::bind_session_to_agent(
        f.repo.path(),
        &AgentLabel::parse(LABEL).unwrap(),
        Tool::Agy,
        &SessionId::parse(other).unwrap(),
    )
    .unwrap();
    f.show("120-permission-exact");
    let w = f.window().unwrap();
    assert_ne!(w.owner, old);
    assert_eq!(w.session, other);
    assert!(
        !w.available,
        "the new conversation has no record of the call"
    );
}

/// What the writer asks once it holds the pane, each condition alone:
/// the remote running, this attempt still the question's, the question
/// not over and its dialog shown, the binding and the pane the agent's.
#[test]
fn the_grant_under_the_lock_checks_each_condition() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let owner = f.window().unwrap().owner;
    let set = |change: &dyn Fn(&mut Asked)| {
        let mut all = f.registry.lock();
        let asked = all.get_mut(LABEL).unwrap();
        asked.attempt = Some((7, Answer::Once));
        asked.over = false;
        asked.visible = true;
        change(asked);
    };
    let grant = || f.registry.authorize(LABEL, &owner, 7, CONVERSATION, PANE);
    set(&|_| {});
    assert_eq!(grant(), Ok(()));
    set(&|a| a.attempt = Some((8, Answer::Once)));
    assert!(grant().is_err(), "another attempt");
    set(&|a| a.over = true);
    assert!(grant().is_err(), "over");
    set(&|a| a.visible = false);
    assert!(grant().is_err(), "not shown");
    set(&|_| {});
    assert!(
        f.registry
            .authorize(LABEL, "agy:other", 7, CONVERSATION, PANE)
            .is_err()
    );
    f.registry.feed.panes(vec![pane_meta("terminal_2")]);
    set(&|_| {});
    assert!(grant().is_err(), "the pane moved");
    f.registry.feed.panes(vec![pane_meta(PANE)]);
    set(&|_| {});
    assert_eq!(grant(), Ok(()));
    f.rebind();
    assert!(grant().is_err(), "rebound");
}

/// With an Unknown attempt pending, agy's record goes missing, then
/// empty, then cut mid-rewrite to an older call of the same command, each told by the
/// follower; then the same call is back and redrawn. None of it is
/// evidence: the owner, the asking state and the fence stay, and nothing
/// is sent twice.
#[test]
fn an_unobservable_record_ends_nothing() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let first = f.ask("Yes, run command");
    *f.pane.transport.lock().unwrap() = Transport::Unconfirmed;
    block_on(f.registry.answer(first.clone()));
    assert_eq!(f.delivery(), Delivery::Unknown);
    *f.pane.transport.lock().unwrap() = Transport::Real;
    let pending = recorded("transcript_permission_pending");
    let older = {
        let mut lines: Vec<Value> = pending
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let mut call = lines.pop().unwrap();
        call["step_index"] = 2.into();
        lines.truncate(2);
        lines.push(call);
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let path = record_path(f.home.path());
    let unobservable: [&dyn Fn(); 3] = [
        &|| std::fs::remove_file(&path).unwrap(),
        &|| f.record(""),
        &|| f.record(&older),
    ];
    for make in unobservable {
        make();
        f.registry.feed.record_changed(LABEL, CONVERSATION);
        f.show("120-permission-exact");
        let w = f.window().expect("still shown");
        assert_eq!(w.owner, first.owner);
        assert_eq!(f.delivery(), Delivery::Unknown);
        assert!(f.asking().is_some());
    }
    f.record(&pending);
    f.registry.feed.record_changed(LABEL, CONVERSATION);
    f.show("120-permission-exact");
    assert_eq!(f.window().unwrap().owner, first.owner);
    assert_eq!(f.delivery(), Delivery::Unknown);
    assert!(f.asking().is_some());
    assert_eq!(
        state(&block_on(f.registry.answer(f.ask("No, cancel")))),
        "unknown"
    );
    assert_eq!(f.keys(), ["49"]);
}

/// A newer call replaces the question, but where the record no longer
/// holds the old call's step its outcome is unknown, so the old call is
/// not recorded as over.
#[test]
fn a_replaced_question_without_its_outcome_is_not_ended() {
    let f = Fixture::new();
    f.show("120-permission-exact");
    let mut newer: Value = serde_json::from_str(
        recorded("transcript_permission_pending")
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    newer["step_index"] = 6.into();
    f.record(&newer.to_string());
    f.show("120-permission-exact");
    assert_eq!(f.window().unwrap().pending[0].id, Value::from(6));
    let pending: Vec<String> = crate::cli::question_state::load(
        &crate::agent_store::agents_root(f.repo.path()).join(LABEL),
        CONVERSATION,
    )
    .unwrap()
    .pending
    .into_iter()
    .map(|q| q.key.tool_use)
    .collect();
    assert_eq!(pending, ["4", "6"]);
}
