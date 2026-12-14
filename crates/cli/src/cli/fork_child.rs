//! The fork child a tool makes on request before launch (OpenCode, agy).
//! The request is recorded before it is sent and the child as soon as a
//! reply names it, so a reply that was lost is never taken for no request
//! and never re-sent: the start refuses until `clank fork recover` settles
//! it.

use std::path::Path;

use anyhow::Context;
use serde_json::Value;

use super::fork::{ForkRequest, ForkSpec, load_fork_spec, save_fork_spec};
use clank_core::agent_config::Session;
use clank_core::ids::{AgentLabel, SessionId};
use clank_core::vocab::Tool;

pub(crate) enum CallError {
    /// The tool never acted: it did not start, or refused before acting.
    Refused(anyhow::Error),
    /// The request may have acted.
    Unknown(anyhow::Error),
}

impl CallError {
    pub(crate) fn into_inner(self) -> anyhow::Error {
        match self {
            CallError::Refused(e) | CallError::Unknown(e) => e,
        }
    }
}

/// What lists the children the tool may have made.
fn listing(tool: Tool) -> &'static str {
    match tool {
        Tool::OpenCode => "`opencode session list` in the source repo",
        _ => "`agy conversations list`",
    }
}

/// What the start after an adoption does with the child.
fn after_adopting(tool: Tool) -> &'static str {
    match tool {
        Tool::OpenCode => "moves it here and confirms it before binding it",
        _ => "binds it and resumes it here",
    }
}

/// A lost reply's consequence, for a person deciding what to do.
pub(crate) fn lost_reply_hint(tool: Tool) -> String {
    format!(
        "{} was asked to fork and its reply was lost, so a child session may exist. \
         Discarding the fork does not delete one; look for it with {}.",
        tool.as_str(),
        listing(tool)
    )
}

fn lost_reply(spec: &ForkSpec, label: &AgentLabel, source: &str) -> String {
    format!(
        "`{label}` was not launched: its {tool} fork of {source} was requested, but no reply \
         naming the child was recorded, so a child session may exist. Look for it with \
         {listing}, then in this \
         fork run either `clank fork recover {label} --child <id>` (the next start {after}) \
         or, after deleting any stray child, `clank fork recover {label} --forget` (the next \
         start forks afresh)",
        tool = spec.tool.as_str(),
        listing = listing(spec.tool),
        after = after_adopting(spec.tool),
    )
}

/// The `tool` session a concurrent start bound `label` to while this one
/// waited for the state lock, which the caller holds. Any binding but that
/// and `superseded` refuses the start.
pub(crate) fn bound_meanwhile(
    repo: &Path,
    label: &AgentLabel,
    tool: Tool,
    superseded: Option<&Session>,
) -> anyhow::Result<Option<Session>> {
    match crate::agent_store::binding(repo, label)? {
        Some(s) if s.tool == tool => Ok(Some(s)),
        Some(s) if Some(&s) != superseded => anyhow::bail!(
            "`{label}` was bound to {} session {} while it was starting",
            s.tool.as_str(),
            s.id.as_str()
        ),
        _ => Ok(None),
    }
}

pub(crate) enum Begun<'a> {
    /// A reply named this child before.
    Recorded(String),
    /// The request is recorded and is now to be sent, once.
    Asking(Asking<'a>),
}

/// A fork request recorded as sent, whose reply [`Asking::settle`] records.
#[must_use = "a recorded request is settled with its reply"]
pub(crate) struct Asking<'a> {
    repo: &'a Path,
    label: &'a AgentLabel,
    spec: &'a mut ForkSpec,
    source: &'a str,
}

/// The child `spec` already has, or the request for one, recorded before
/// it is sent. A request whose reply was lost refuses.
pub(crate) fn begin<'a>(
    repo: &'a Path,
    label: &'a AgentLabel,
    spec: &'a mut ForkSpec,
    source: &'a str,
) -> anyhow::Result<Begun<'a>> {
    match &spec.fork_request {
        Some(ForkRequest { child_id: Some(c) }) => {
            anyhow::ensure!(
                c != source,
                "`{label}`'s recorded fork child is its source {source}; it is never resumed \
                 as the child"
            );
            return Ok(Begun::Recorded(c.clone()));
        }
        Some(ForkRequest { child_id: None }) => anyhow::bail!(lost_reply(spec, label, source)),
        None => {}
    }
    spec.fork_request = Some(ForkRequest { child_id: None });
    save_fork_spec(repo, label, spec)?;
    Ok(Begun::Asking(Asking {
        repo,
        label,
        spec,
        source,
    }))
}

impl Asking<'_> {
    /// Record the child `child_of` reads from `reply`. A refusal clears the
    /// request; any other failure keeps it, unanswered.
    pub(crate) fn settle(
        self,
        reply: Result<Value, CallError>,
        child_of: fn(&Value) -> Option<&str>,
    ) -> anyhow::Result<String> {
        let Asking {
            repo,
            label,
            spec,
            source,
        } = self;
        let reply = match reply {
            Ok(reply) => reply,
            Err(CallError::Refused(e)) => {
                spec.fork_request = None;
                save_fork_spec(repo, label, spec)?;
                return Err(e.context(format!(
                    "`{label}` was not launched: {} did not fork {source}",
                    spec.tool.as_str()
                )));
            }
            Err(CallError::Unknown(e)) => return Err(e.context(lost_reply(spec, label, source))),
        };
        let child = child_of(&reply)
            .filter(|c| *c != source)
            .with_context(|| {
                format!(
                    "{}'s fork reply names no child other than the source: {reply}. {}",
                    spec.tool.as_str(),
                    lost_reply(spec, label, source)
                )
            })?
            .to_string();
        spec.fork_request = Some(ForkRequest {
            child_id: Some(child.clone()),
        });
        save_fork_spec(repo, label, spec)?;
        Ok(child)
    }
}

pub(crate) enum Recovery {
    Adopt(String),
    Forget,
}

/// Settle `label`'s unanswered fork request, and nothing else's.
pub(crate) fn recover(
    repo: &Path,
    label: &AgentLabel,
    recovery: Recovery,
) -> anyhow::Result<String> {
    let _guard = crate::agent_store::hold_state(repo, label)?;
    if let Some(s) = crate::agent_store::binding(repo, label)? {
        anyhow::bail!(
            "`{label}` is bound to {} session {}; there is no fork to recover",
            s.tool.as_str(),
            s.id.as_str()
        );
    }
    let mut spec = load_fork_spec(repo, label)?
        .filter(|s| matches!(s.tool, Tool::OpenCode | Tool::Agy))
        .with_context(|| format!("`{label}` has no OpenCode or agy fork intent in this repo"))?;
    let tool = spec.tool.as_str();
    match &spec.fork_request {
        None => anyhow::bail!("`{label}`'s {tool} fork was never requested; just start it"),
        Some(ForkRequest { child_id: Some(c) }) => anyhow::bail!(
            "`{label}`'s {tool} fork already has child {c}; `clank agent start {label}` {}",
            after_adopting(spec.tool)
        ),
        Some(ForkRequest { child_id: None }) => {}
    }
    let done = match recovery {
        Recovery::Adopt(child) => {
            SessionId::parse(&child)
                .map_err(|e| anyhow::anyhow!("`{child}` is not a session id: {e}"))?;
            anyhow::ensure!(
                spec.from_session.as_deref() != Some(child.as_str()),
                "{child} is the fork's source session, not its child"
            );
            let done = format!(
                "`{label}` adopts {child}; `clank agent start {label}` {}",
                after_adopting(spec.tool)
            );
            spec.fork_request = Some(ForkRequest {
                child_id: Some(child),
            });
            done
        }
        Recovery::Forget => {
            spec.fork_request = None;
            format!("`{label}`'s fork request is forgotten; its next start forks afresh")
        }
    };
    save_fork_spec(repo, label, &spec)?;
    Ok(done)
}
