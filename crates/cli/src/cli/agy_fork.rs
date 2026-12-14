//! agy fork preparation. agy's `session/fork` over its own ACP server
//! (`agy acp`) copies a conversation to a new id with the cwd it is given;
//! agy 1.5.30 needed no token or address from another agy process for it.
//! The child is bound before launch, since a `--conversation` resume fires
//! no SessionStart to bind it, and launched as an ordinary resume.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use serde_json::{Value, json};

use super::acp::Failed;
use super::fork::load_fork_spec;
use super::fork_child::{Begun, CallError};
use clank_core::agent_config::Session;
use clank_core::ids::{AgentLabel, SessionId};
use clank_core::vocab::Tool;

#[cfg(test)]
#[path = "agy_fork_tests.rs"]
pub(crate) mod tests;

/// The agy the launched pane will use, so the child lands in the store
/// that pane's `--conversation` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Backend {
    pub program: String,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
}

/// agy as a start reaches it.
#[async_trait::async_trait(?Send)]
pub(crate) trait Acp {
    /// `session/fork` of `source` into `backend.cwd`, answering its result.
    async fn fork(&self, backend: &Backend, source: &str) -> Result<Value, CallError>;
}

pub(crate) struct Cli {
    pub budget: Duration,
}

/// agy 1.5.30 answered a fork in a few seconds; its server boots first.
pub(crate) const AGY_FORK_BUDGET: Duration = Duration::from_secs(60);

impl Default for Cli {
    fn default() -> Self {
        Self {
            budget: AGY_FORK_BUDGET,
        }
    }
}

#[async_trait::async_trait(?Send)]
impl Acp for Cli {
    async fn fork(&self, backend: &Backend, source: &str) -> Result<Value, CallError> {
        use crate::proc_run::{Identity, Spec};
        // No identity: agy's hooks in the helper must not bind it as the agent.
        let spec = Spec::new(&backend.program)
            .arg("acp")
            .cwd(&backend.cwd)
            .envs(&backend.env)
            .identity(Identity::Forbid);
        super::acp::exchange(
            "agy",
            spec,
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
            offers_fork,
            Some((
                "session/fork",
                json!({"sessionId": source, "cwd": backend.cwd, "mcpServers": []}),
            )),
            self.budget,
        )
        .await
        .map_err(classify)
    }
}

/// An agy whose `initialize` does not offer `session/fork` is never asked.
pub(crate) fn offers_fork(init: &Value) -> anyhow::Result<()> {
    anyhow::ensure!(
        init.pointer("/agentCapabilities/sessionCapabilities/fork")
            .is_some_and(Value::is_object),
        "this agy does not offer session/fork: {init}"
    );
    Ok(())
}

/// agy answers a fork of an unknown source with `-32002 Session not found`
/// (observed on 1.5.30), a lookup that precedes any copy. Every other
/// rejection may have come after it acted.
fn classify(failed: Failed) -> CallError {
    match failed {
        Failed::Unsent(e) => CallError::Refused(e),
        Failed::Rejected(e, error)
            if error.get("code").and_then(Value::as_i64) == Some(-32002)
                && error
                    .get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.starts_with("Session not found")) =>
        {
            CallError::Refused(e)
        }
        Failed::Sent(e) | Failed::Rejected(e, _) => CallError::Unknown(e),
    }
}

pub(crate) fn child_of(result: &Value) -> Option<&str> {
    result.get("sessionId").and_then(Value::as_str)
}

/// Fork the source (once per intent) into `backend.cwd` and bind `label`
/// to the child. The intent is kept: the launch consumes it. All under the
/// agent's state lock, so concurrent starts serialize and later ones find
/// the binding.
pub(crate) async fn prepare(
    repo: &Path,
    label: &AgentLabel,
    backend: &Backend,
    superseded: Option<&Session>,
    acp: &dyn Acp,
) -> anyhow::Result<Session> {
    let guard = crate::agent_store::hold_state(repo, label)?;
    if let Some(s) = super::fork_child::bound_meanwhile(repo, label, Tool::Agy, superseded)? {
        return Ok(s);
    }
    let mut spec = load_fork_spec(repo, label)?
        .filter(|s| s.tool == Tool::Agy)
        .context("the agy fork intent disappeared before preparation")?;
    let source = spec
        .from_session
        .clone()
        .context("an agy fork intent without a source is launched fresh")?;
    let child = match super::fork_child::begin(repo, label, &mut spec, &source)? {
        Begun::Recorded(child) => child,
        Begun::Asking(asking) => asking.settle(acp.fork(backend, &source).await, child_of)?,
    };
    let child_id = SessionId::parse(&child)
        .map_err(|e| anyhow::anyhow!("agy fork child `{child}` is not a session id: {e}"))?;
    crate::agent_store::reserve_locked(&guard, Tool::Agy, superseded, || Ok(child_id))
        .with_context(|| format!("`{label}` was not launched: its session could not be bound"))
}
