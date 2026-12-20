//! agy's permission dialogs as remote questions (`agy_permission`).
//!
//! A question's identity and its end are `agy_asking`'s, the model the
//! monitor records the agent's asking state from; the remote records none
//! of it. How the dialog is drawn is presentation and never moves the
//! delivery fence. Each event moves a question on its own: a viewport
//! changes presentation and visibility, a record change settles it, a
//! rebinding withdraws it, pane closure or lost observation hides it, and
//! an answer's transport reports an attempt whose outcome only the record
//! confirms. Nothing here polls, and an answer that cannot be confirmed is
//! never resent.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use clank_core::Tool;
use clank_web::request::{BrowserReply, QuestionAnswer};
use serde_json::Value;

use super::feed::Seen as Fed;
use super::native_questions::{Delivery, Request, Window, answer_reply as reply, is_wire_id};
use super::transcript::questions::{Choice, Field, Provider, Question};
use super::{Feed, Panes};
use crate::cli::agy_asking::{self as asking, read_record as read};
use crate::cli::agy_permission::{self as permission, Answer, Ask, Seen};

/// The one field of an agy permission question.
pub(crate) const FIELD: &str = "permission";

const UNREAD: &str = "clank cannot read this dialog of agy's. Answer in the terminal.";
const HIDDEN: &str = "agy's pane does not show this dialog now. Answer in the terminal.";
const STOPPING: &str = "The remote is stopping. Answer in the terminal.";

/// What a delivery may become: agy's recorded outcome is final, and a
/// transport's later word does not undo it.
fn advance(from: Delivery, to: Delivery) -> Delivery {
    match from {
        Delivery::Answered | Delivery::Local => from,
        _ => to,
    }
}

/// One agent's question.
struct Asked {
    session: String,
    record: PathBuf,
    /// Its generation: a new identity is a new owner on the page.
    owner: String,
    /// Its identity, when agy recorded the call the dialog shows. Without
    /// one it is shown and never answered.
    question: Option<asking::Question>,
    pane: String,
    /// The dialog as last drawn, read again when the record changes.
    screen: String,
    shown: Option<Ask>,
    unread: Option<String>,
    /// Drawn in the agent's live pane in the last viewport, while panes are
    /// observed.
    visible: bool,
    attempt: Option<(u64, Answer)>,
    delivery: Delivery,
}

pub(crate) struct Registry {
    repo: PathBuf,
    home: Option<PathBuf>,
    feed: Feed,
    panes: Arc<dyn Panes>,
    epoch: String,
    next: AtomicU64,
    stopped: AtomicBool,
    asked: Mutex<BTreeMap<String, Asked>>,
}

/// The question text: what agy says it asks, the command, and the options
/// it offers that only the terminal can give.
fn text(ask: &Ask) -> String {
    let mut out = String::new();
    if let Some(reason) = &ask.reason {
        out.push_str(reason);
        out.push_str("\n\n");
    }
    out.push_str("Requesting permission for:\n");
    out.push_str(&ask.command);
    out.push_str("\n\nRun this command?");
    if !ask.local.is_empty() {
        out.push_str("\n\nIn the terminal only:");
        for label in &ask.local {
            out.push_str("\n• ");
            out.push_str(label);
        }
    }
    out
}

/// The dialog `screen` shows, read against agy's record at `record`.
fn read_dialog(screen: &str, record: &Path) -> Option<Ask> {
    match permission::seen(screen) {
        Seen::Permission(dialog) => {
            let call = read(record).as_deref().and_then(permission::pending_call);
            Some(permission::ask(&dialog, call.as_ref()))
        }
        _ => None,
    }
}

impl Asked {
    fn over(&self) -> bool {
        self.question
            .as_ref()
            .is_some_and(|q| q.settled().is_some())
    }

    fn request(&self) -> Request {
        let step = self.question.as_ref().map(|q| q.call().step);
        let answerable = self.shown.as_ref().filter(|a| a.refused.is_none());
        let options = answerable
            .map(|a| {
                a.answers
                    .iter()
                    .map(|(answer, _)| Choice {
                        label: answer.label().into(),
                        description: match answer {
                            Answer::Once => "Run it this once.".into(),
                            Answer::Cancel => "Refuse it; agy tells the model.".into(),
                        },
                    })
                    .collect()
            })
            .unwrap_or_default();
        let question = match (&self.shown, &self.unread) {
            (Some(ask), _) => text(ask),
            (None, Some(unread)) => format!("{unread}\n\n{UNREAD}"),
            (None, None) => UNREAD.into(),
        };
        Request {
            id: step.map_or(Value::Null, Value::from),
            turn: self.session.clone(),
            item: step.map_or_else(|| "agy:dialog".into(), |s| format!("agy:{s}:call:0")),
            blocking: true,
            question: Question {
                provider: Provider::Agy,
                fields: vec![Field {
                    id: Some(FIELD.into()),
                    header: "Permission".into(),
                    question,
                    multi_select: false,
                    is_secret: false,
                    is_other: false,
                    options,
                }],
            },
            delivery: self.delivery,
        }
    }

    fn window(&self, stopping: bool) -> Window {
        let refused = self.shown.as_ref().map_or(Some(UNREAD), |a| a.refused);
        let reason = if stopping {
            Some(STOPPING)
        } else if self.over() {
            None
        } else if !self.visible {
            Some(HIDDEN)
        } else {
            refused
        };
        Window {
            session: self.session.clone(),
            owner: self.owner.clone(),
            available: reason.is_none() && !self.over(),
            reason: reason.map(str::to_string),
            pending: vec![self.request()],
            ended: None,
            covers_input: self.visible && !self.over() && !stopping,
        }
    }
}

impl Registry {
    pub(crate) fn new(
        repo: PathBuf,
        home: Option<PathBuf>,
        feed: Feed,
        panes: Arc<dyn Panes>,
    ) -> Arc<Self> {
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).expect("agy question nonce");
        Arc::new(Self {
            repo,
            home,
            feed,
            panes,
            epoch: nonce.iter().map(|b| format!("{b:02x}")).collect(),
            next: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            asked: Mutex::new(BTreeMap::new()),
        })
    }

    /// Have the feed tell this registry what it learns.
    pub(crate) fn watch(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        self.feed.watch(Arc::new(move |seen| {
            if let Some(me) = me.upgrade() {
                me.on(seen);
            }
        }));
    }

    pub(crate) fn owns(&self, agent: &str) -> bool {
        self.lock().contains_key(agent)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Asked>> {
        self.asked.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stopping(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// The owner stops: nothing it showed can be answered any more.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let all = self.lock();
        for (label, asked) in all.iter() {
            self.publish(label, asked);
        }
    }

    /// The conversation bound to `label` and its record, while it is
    /// agy's.
    fn bound(&self, label: &str) -> Option<(String, PathBuf)> {
        let (session, tool, path) =
            super::chat_source(&self.repo, self.home.as_deref(), label).ok()?;
        (tool == Tool::Agy).then_some((session, path))
    }

    fn publish(&self, label: &str, asked: &Asked) {
        self.feed
            .question_claim(label, Some(asked.window(self.stopping())));
    }

    fn withdraw(&self, label: &str, asked: &Asked) {
        self.feed.question_release(label, &asked.owner);
    }

    pub(crate) fn on(&self, seen: Fed<'_>) {
        if self.stopping() {
            return;
        }
        match seen {
            Fed::Viewport(pane, viewport) => self.viewport(pane, viewport),
            Fed::Record { agent, session } => self.record(agent, session),
            Fed::Panes => self.hide_unless(|label, asked| {
                self.feed.pane_label(&asked.pane).as_deref() == Some(label)
            }),
            Fed::Stalled(true) => self.hide_unless(|_, _| false),
            Fed::Stalled(false) => {}
        }
    }

    /// Hide every question whose pane `keep` no longer vouches for.
    fn hide_unless(&self, keep: impl Fn(&str, &Asked) -> bool) {
        let mut all = self.lock();
        for (label, asked) in all.iter_mut() {
            if asked.visible && !keep(label, asked) {
                asked.visible = false;
                self.publish(label, asked);
            }
        }
    }

    /// One viewport of `pane`: the dialog's presentation and whether it is
    /// drawn.
    fn viewport(&self, pane: &str, viewport: &[String]) {
        let Some(label) = self.feed.pane_label(pane) else {
            return;
        };
        let screen = viewport.join("\n");
        let seen = permission::seen(&screen);
        let mut all = self.lock();
        // Every agent's every redraw comes here; only a dialog, or a
        // question already shown, is worth reading the binding for.
        if seen == Seen::Nothing && !all.contains_key(&label) {
            return;
        }
        let Some((session, record)) = self.bound(&label) else {
            if let Some(old) = all.remove(&label) {
                self.withdraw(&label, &old);
            }
            return;
        };
        if all.get(&label).is_some_and(|a| a.session != session) {
            let old = all.remove(&label).expect("present");
            self.withdraw(&label, &old);
        }
        let (shown, unread) = match seen {
            Seen::Nothing => {
                if let Some(asked) = all.get_mut(&label).filter(|a| a.visible) {
                    asked.visible = false;
                    self.publish(&label, asked);
                }
                return;
            }
            Seen::Permission(_) => (read_dialog(&screen, &record), None),
            Seen::Unrecognised(text) => (None, Some(text)),
        };
        self.present(
            &mut all, &label, pane, session, record, screen, shown, unread,
        );
    }

    /// Show what was drawn: as the question already shown when it is the
    /// same call (or, unidentified, the same unidentified dialog), else as
    /// a new question.
    #[allow(clippy::too_many_arguments)]
    fn present(
        &self,
        all: &mut BTreeMap<String, Asked>,
        label: &str,
        pane: &str,
        session: String,
        record: PathBuf,
        screen: String,
        shown: Option<Ask>,
        unread: Option<String>,
    ) {
        let call = shown.as_ref().and_then(Ask::call);
        if let Some(asked) = all.get_mut(label) {
            let same = match &asked.question {
                Some(was) => was.continues(call.as_ref()),
                None => call.is_none(),
            };
            if same && !asked.over() {
                if call.as_ref() == asked.question.as_ref().map(asking::Question::call) {
                    asked.shown = shown;
                    asked.unread = unread;
                } else if let Some(kept) = asked.shown.as_mut() {
                    kept.refused = Some(
                        shown
                            .and_then(|a| a.refused)
                            .unwrap_or(permission::MISMATCHED),
                    );
                }
                asked.pane = pane.into();
                asked.screen = screen;
                asked.visible = true;
                self.publish(label, asked);
                return;
            }
            let old = all.remove(label).expect("present");
            self.withdraw(label, &old);
        }
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let asked = Asked {
            question: call.map(|call| asking::Question::new(&session, call)),
            session,
            record,
            owner: format!("agy:{}:{n}", self.epoch),
            pane: pane.into(),
            screen,
            shown,
            unread,
            visible: true,
            attempt: None,
            delivery: Delivery::Pending,
        };
        self.publish(label, &asked);
        all.insert(label.into(), asked);
    }

    /// `agent`'s record for `session` changed: settle its question, or
    /// give an unidentified one its identity.
    fn record(&self, agent: &str, session: &str) {
        let mut all = self.lock();
        let Some(asked) = all.get_mut(agent).filter(|a| a.session == session) else {
            return;
        };
        let Some(question) = asked.question.as_mut() else {
            if asked.visible
                && let Some(shown) = read_dialog(&asked.screen, &asked.record)
                && shown.call().is_some()
            {
                let (pane, record, screen) = (
                    asked.pane.clone(),
                    asked.record.clone(),
                    asked.screen.clone(),
                );
                self.present(
                    &mut all,
                    agent,
                    &pane,
                    session.into(),
                    record,
                    screen,
                    Some(shown),
                    None,
                );
            }
            return;
        };
        let Some(settled) = question.recorded(&asking::Record::read(&asked.record)) else {
            return;
        };
        match asked.attempt {
            Some((_, answer)) => {
                let outcome = if answer.led_to(settled) {
                    Delivery::Answered
                } else {
                    Delivery::Local
                };
                asked.delivery = advance(asked.delivery, outcome);
                self.publish(agent, asked);
            }
            None => {
                let old = all.remove(agent).expect("present");
                self.withdraw(agent, &old);
            }
        }
    }

    /// Rebinding withdraws a question whatever the pane shows.
    pub(crate) fn reconcile(&self) {
        let mut all = self.lock();
        let labels: Vec<String> = all.keys().cloned().collect();
        for label in labels {
            let current = self.bound(&label).map(|(session, _)| session);
            if current.as_deref() != all.get(&label).map(|a| a.session.as_str()) {
                let old = all.remove(&label).expect("listed");
                self.withdraw(&label, &old);
            }
        }
    }

    /// Whether attempt `attempt` of `owner`'s question may still send its
    /// key: asked under the pane's lock, after the wait for it.
    fn authorize(
        &self,
        label: &str,
        owner: &str,
        attempt: u64,
        session: &str,
        pane: &str,
    ) -> Result<(), String> {
        if self.stopping() {
            return Err("the remote is stopping".into());
        }
        let all = self.lock();
        let Some(asked) = all.get(label).filter(|a| a.owner == owner) else {
            return Err("the question was withdrawn".into());
        };
        if asked.attempt.map(|(n, _)| n) != Some(attempt) || asked.over() {
            return Err("the question is no longer this answer's".into());
        }
        if !asked.visible {
            return Err("agy's pane does not show the dialog".into());
        }
        if self.bound(label).map(|(s, _)| s).as_deref() != Some(session) {
            return Err("the agent was rebound".into());
        }
        if self.feed.pane_label(pane).as_deref() != Some(label) {
            return Err(format!("pane `{pane}` is no longer `{label}`'s"));
        }
        Ok(())
    }

    /// How one attempt's transport ended, applied to whatever the question
    /// has become meanwhile.
    fn sent(
        &self,
        label: &str,
        owner: &str,
        attempt: u64,
        result: &Result<(), crate::cli::open_zellij::PaneWrite>,
    ) {
        use crate::cli::open_zellij::PaneWrite;
        let mut all = self.lock();
        let Some(asked) = all
            .get_mut(label)
            .filter(|a| a.owner == owner && a.attempt.map(|(n, _)| n) == Some(attempt))
        else {
            return;
        };
        match result {
            Ok(()) => asked.delivery = advance(asked.delivery, Delivery::Submitted),
            Err(PaneWrite::NotStarted(_)) => {
                if asked.delivery == Delivery::Sending {
                    asked.delivery = Delivery::Pending;
                    asked.attempt = None;
                }
            }
            Err(PaneWrite::Unknown(_)) => {
                asked.delivery = advance(asked.delivery, Delivery::Unknown)
            }
        }
        self.publish(label, asked);
    }

    pub(crate) async fn answer(self: &Arc<Self>, ask: QuestionAnswer) -> BrowserReply {
        let (pane, shown, answer, owner, session, attempt) = {
            let mut all = self.lock();
            let Some(asked) = all.get_mut(&ask.agent).filter(|a| {
                a.owner == ask.owner
                    && a.session == ask.session
                    && is_wire_id(&a.request().id, &ask.id)
                    && a.session == ask.turn
                    && a.request().item == ask.item
            }) else {
                return reply(
                    409,
                    "stale",
                    "agy's dialog changed or was answered. No answer was sent.",
                );
            };
            if asked.attempt.is_some() {
                return reply(
                    409,
                    "unknown",
                    "An answer was already sent. Check Terminal before taking further action.",
                );
            }
            let window = asked.window(self.stopping());
            if !window.available {
                return reply(
                    409,
                    "unavailable",
                    window.reason.as_deref().unwrap_or(UNREAD),
                );
            }
            let Some(shown) = asked.shown.clone() else {
                return reply(409, "unavailable", UNREAD);
            };
            let chosen = match ask.answers.get(FIELD).map(Vec::as_slice) {
                Some([label]) if ask.answers.len() == 1 => shown
                    .answers
                    .iter()
                    .map(|(a, _)| *a)
                    .find(|a| a.label() == label),
                _ => None,
            };
            let Some(answer) = chosen else {
                return reply(
                    400,
                    "invalid",
                    "Choose one of the offered answers. No answer was sent.",
                );
            };
            let attempt = self.next.fetch_add(1, Ordering::Relaxed);
            asked.attempt = Some((attempt, answer));
            asked.delivery = advance(asked.delivery, Delivery::Sending);
            self.publish(&ask.agent, asked);
            (
                asked.pane.clone(),
                shown,
                answer,
                asked.owner.clone(),
                asked.session.clone(),
                attempt,
            )
        };
        let me = self.clone();
        let (label, owner2, session2, pane2) = (
            ask.agent.clone(),
            owner.clone(),
            session.clone(),
            pane.clone(),
        );
        let sent = tokio::task::spawn_blocking(move || {
            let authorize = || me.authorize(&label, &owner2, attempt, &session2, &pane2);
            let now = |screen: &str| {
                let (bound, record) = me.bound(&label)?;
                (bound == session2).then(|| read_dialog(screen, &record))?
            };
            me.panes
                .answer_agy(&pane2, &label, &shown, answer, &authorize, &now)
        })
        .await
        .unwrap_or_else(|_| {
            Err(crate::cli::open_zellij::PaneWrite::Unknown(
                "the answer's writer stopped".into(),
            ))
        });
        self.sent(&ask.agent, &owner, attempt, &sent);
        match sent {
            Ok(()) => reply(
                202,
                "submitted",
                "Answer sent to agy's dialog; awaiting agy's record of it.",
            ),
            Err(crate::cli::open_zellij::PaneWrite::NotStarted(why)) => {
                reply(409, "stale", &format!("No answer was sent: {why}."))
            }
            Err(e) => reply(
                clank_web::request::OUTCOME_UNKNOWN,
                "unknown",
                &format!("Delivery is unconfirmed ({e}). Check Terminal before trying again."),
            ),
        }
    }
}

#[cfg(test)]
#[path = "agy_questions_tests.rs"]
mod tests;
