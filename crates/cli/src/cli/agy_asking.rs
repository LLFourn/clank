//! agy's permission dialog (`agy_permission`) as a question the agent is
//! asking: one model for the monitor, which alone records the agent's
//! asking state from it, and the remote, which shows and answers it.
//!
//! A question's identity is the bound conversation and the call agy
//! recorded for the dialog: how the dialog is drawn (wrapping at a width,
//! cut labels, a moment it cannot be read) never changes it. It is asked
//! only once the dialog is seen drawn showing that call: the call recorded
//! alone is not asking, since agy records it before drawing the dialog, and
//! records the same for a call that was allowed and still runs. It ends
//! only on agy's record of its outcome or of another call at its step; a
//! record that cannot be read, or does not reach its step, ends nothing.

use std::path::{Path, PathBuf};

use crate::cli::agy_permission::{self as permission, Call, Observed, Settled};
use crate::cli::question_state::{Key, Observation};

/// How far back agy's record is read: the remote's window, since a
/// conversation's record runs to hundreds of megabytes and a dialog's call
/// is its newest step.
const WINDOW: u64 = 4 * 1024 * 1024;

/// agy's record at `path`, its whole records within [`WINDOW`] of its end,
/// or `None` when it could not be read.
pub(crate) fn read_record(path: &Path) -> Option<String> {
    let (_, lines) = crate::cli::web::transcript::Tail::open(path, WINDOW).ok()?;
    Some(
        lines
            .into_iter()
            .map(|l| l.text)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// agy's record as evidence of its questions: the window a dialog's call
/// is read from, and the whole record, read only for a question that
/// window does not reach, since a command's output can push its call out
/// of the window before its outcome is read.
#[derive(Debug, Default)]
pub(crate) struct Record {
    path: Option<PathBuf>,
    window: Option<String>,
    whole: std::cell::OnceCell<Option<String>>,
}

impl Record {
    pub(crate) fn read(path: &Path) -> Self {
        Record {
            path: Some(path.to_path_buf()),
            window: read_record(path),
            whole: std::cell::OnceCell::new(),
        }
    }

    /// A record whose window is all of `text`, `None` when it could not be
    /// read.
    #[cfg(test)]
    pub(crate) fn of(text: Option<&str>) -> Self {
        Record {
            path: None,
            window: text.map(str::to_string),
            whole: text.map(str::to_string).into(),
        }
    }

    pub(crate) fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    fn whole(&self) -> Option<&str> {
        self.whole
            .get_or_init(|| {
                let path = self.path.as_ref()?;
                std::fs::read_to_string(path).ok()
            })
            .as_deref()
    }

    fn settled(&self, call: &Call) -> Observed {
        match permission::settled(self.window(), call) {
            Observed::Unobservable => permission::settled(self.whole(), call),
            seen => seen,
        }
    }

    fn call_at(&self, step: u64) -> Option<Option<Call>> {
        self.window()
            .and_then(|w| permission::call_at(w, step))
            .or_else(|| permission::call_at(self.whole()?, step))
    }
}

/// One identified question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Question {
    session: String,
    call: Call,
    settled: Option<Settled>,
}

impl Question {
    pub(crate) fn new(session: &str, call: Call) -> Self {
        Question {
            session: session.to_string(),
            call,
            settled: None,
        }
    }

    pub(crate) fn call(&self) -> &Call {
        &self.call
    }

    pub(crate) fn settled(&self) -> Option<Settled> {
        self.settled
    }

    /// Whether a dialog drawn showing `now`, `None` when drawn without an
    /// identity, is still this question. Only a newer call is the record
    /// moving on: an older one newest is a record cut short mid-rewrite.
    pub(crate) fn continues(&self, now: Option<&Call>) -> bool {
        now.is_none_or(|now| *now == self.call || now.step < self.call.step)
    }

    /// What `record` says of the call: its outcome, the first time it holds
    /// one.
    pub(crate) fn recorded(&mut self, record: &Record) -> Option<Settled> {
        if self.settled.is_some() {
            return None;
        }
        let Observed::Outcome(settled) = record.settled(&self.call) else {
            return None;
        };
        self.settled = Some(settled);
        Some(settled)
    }

    fn key(&self) -> Key {
        key(&self.session, self.call.step)
    }

    fn asked(&self) -> Observation {
        let head = self.call.command.lines().next().unwrap_or_default();
        let header = format!("agy asks to run `{head}`");
        Observation::Asked {
            key: self.key(),
            input: header.clone(),
            header,
        }
    }
}

fn key(session: &str, step: u64) -> Key {
    Key {
        session: session.to_string(),
        prompt: permission::PROMPT.into(),
        tool_use: step.to_string(),
    }
}

/// The steps of `session`'s questions the agent's asking state holds as
/// asked.
pub(crate) fn held(state: &crate::cli::question_state::State, session: &str) -> Vec<u64> {
    state
        .pending
        .iter()
        .filter(|q| q.key.session == session && q.key.prompt == permission::PROMPT)
        .filter_map(|q| q.key.tool_use.parse().ok())
        .collect()
}

/// One agent's questions in its bound conversation, and the evidence that
/// records them: asked once seen drawn, over once the record settles them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asking {
    session: String,
    /// Asked and not settled, oldest first.
    open: Vec<Question>,
    /// The steps of questions the asking state held as asked when this
    /// began, whose calls the record has not shown it yet.
    unread: Vec<u64>,
}

impl Asking {
    /// `session`'s questions, the asking state holding those at `held`
    /// steps asked.
    pub(crate) fn resumed(session: &str, held: Vec<u64>) -> Self {
        Asking {
            session: session.to_string(),
            open: Vec::new(),
            unread: held,
        }
    }

    /// A dialog drawn showing `call`, the call the record waits on.
    pub(crate) fn drawn(&mut self, call: Call) -> Option<Observation> {
        if self.open.last().is_some_and(|q| q.continues(Some(&call))) {
            return None;
        }
        let question = Question::new(&self.session, call);
        let asked = question.asked();
        self.open.push(question);
        Some(asked)
    }

    /// What `record` says of each open question.
    pub(crate) fn recorded(&mut self, record: &Record) -> Vec<Observation> {
        let mut out = Vec::new();
        let mut read = Vec::new();
        self.unread.retain(|step| match record.call_at(*step) {
            None => true,
            Some(Some(call)) => {
                read.push(Question::new(&self.session, call));
                false
            }
            Some(None) => {
                out.push(Observation::Result {
                    key: key(&self.session, *step),
                });
                false
            }
        });
        read.append(&mut self.open);
        self.open = read;
        for question in &mut self.open {
            if question.recorded(record).is_some() {
                out.push(Observation::Result {
                    key: question.key(),
                });
            }
        }
        self.open.retain(|q| q.settled().is_none());
        out
    }

    /// Whether `call`, the call the record waits on, is not yet known to be
    /// asked.
    pub(crate) fn unseen(&self, call: &Call) -> bool {
        !self.open.iter().any(|q| q.call() == call)
    }
}

#[cfg(test)]
#[path = "agy_asking_tests.rs"]
mod tests;
