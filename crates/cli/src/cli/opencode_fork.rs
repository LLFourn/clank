//! OpenCode 2 fork preparation. OpenCode 2 dropped the interactive
//! `--fork`, and `mini --fork` leaves the child stored in the parent's
//! directory, where OpenCode would run its tools. So the child is made with
//! `session.fork`, moved with `session.move`, confirmed with `session.get`,
//! and only then bound and launched as an ordinary `--session` resume.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::{Value, json};

use super::fork::load_fork_spec;
use super::fork_child::Begun;
pub(crate) use super::fork_child::CallError;
use clank_core::agent_config::{LaunchConfig, Session};
use clank_core::ids::{AgentLabel, SessionId};
use clank_core::vocab::Tool;

#[cfg(test)]
#[path = "opencode_fork_tests.rs"]
pub(crate) mod tests;

/// The OpenCode the launched pane will use: preparing through any other
/// store leaves `--session` naming a session the pane's OpenCode lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Backend {
    pub program: String,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// The profile's `--standalone` or `--server <url>`, which `opencode
    /// api` takes too.
    pub server: Vec<String>,
}

/// The args of `launch` that select OpenCode's server.
pub(crate) fn server_args(launch: Option<&LaunchConfig>) -> Vec<String> {
    let args = launch.map(|l| l.args.as_slice()).unwrap_or_default();
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--standalone" || arg.starts_with("--server=") {
            out.push(arg.clone());
        } else if arg == "--server" {
            out.push(arg.clone());
            out.extend(it.next().cloned());
        }
    }
    out
}

/// OpenCode as a start reaches it: its API, and its store.
pub(crate) trait Api {
    /// `opencode api <method> --param sessionID=<session> [-d <body>]`,
    /// answering the `data` it prints.
    fn call(
        &self,
        backend: &Backend,
        method: &str,
        session: &str,
        body: Option<Value>,
    ) -> Result<Value, CallError>;

    /// What the store `backend`'s pane reads says of `session`.
    fn stored(&self, backend: &Backend, session: &str) -> super::opencode_session::Stored;
}

pub(crate) struct Cli;

/// One `opencode api` call: the program boots its server first.
const OPENCODE_API_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);

impl Api for Cli {
    fn call(
        &self,
        backend: &Backend,
        method: &str,
        session: &str,
        body: Option<Value>,
    ) -> Result<Value, CallError> {
        use crate::proc_run::{Group, Identity, Out, RunError, Spec};
        let mut cmd = Spec::new(&backend.program)
            .arg("api")
            .args(&backend.server)
            .args([method, "--param", &format!("sessionID={session}")])
            .cwd(&backend.cwd);
        if let Some(body) = body {
            cmd = cmd.args(["-d", &body.to_string()]);
        }
        let ran = crate::proc_run::run_blocking(
            cmd.identity(Identity::ScrubInherited)
                .envs(&backend.env)
                .stdout(Out::Capture { cap: 64 << 20 })
                .stderr(Out::Capture { cap: 1 << 20 })
                .group(Group::New),
            OPENCODE_API_BUDGET,
        );
        let out = match ran {
            Ok(out) => out,
            Err(RunError::Spawn(e)) => {
                return Err(CallError::Refused(
                    anyhow::Error::from(e)
                        .context(format!("running `{} api {method}`", backend.program)),
                ));
            }
            // It ran: whatever it was asked to change may have changed.
            Err(e) => {
                return Err(CallError::Unknown(anyhow::Error::from(e).context(format!(
                    "running `{} api {method}` for {session}",
                    backend.program
                ))));
            }
        };
        let printed: Option<Value> = serde_json::from_slice(&out.stdout).ok();
        let failed = || {
            anyhow::anyhow!(
                "`{} api {method}` for {session} failed ({}): {}{}",
                backend.program,
                out.status,
                String::from_utf8_lossy(&out.stdout).trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            )
        };
        if out.status.success() {
            if let Some(data) = printed.as_ref().and_then(|v| v.get("data")) {
                return Ok(data.clone());
            }
            // `session.move` and `session.update` answer 204 No Content;
            // `session.get` is what proves placement.
            if ["session.move", "session.update"].contains(&method)
                && out.stdout.trim_ascii().is_empty()
            {
                return Ok(Value::Null);
            }
        }
        if printed.as_ref().is_some_and(names_missing_session) {
            return Err(CallError::Refused(failed()));
        }
        Err(CallError::Unknown(failed()))
    }

    fn stored(&self, backend: &Backend, session: &str) -> super::opencode_session::Stored {
        super::opencode_session::Store::of(&backend.server, &|k| {
            backend
                .env
                .get(k)
                .cloned()
                .or_else(|| std::env::var(k).ok())
        })
        .lookup(session)
    }
}

/// OpenCode's `SessionNotFoundError` is raised on lookup, before any write.
fn names_missing_session(printed: &Value) -> bool {
    [printed, printed.get("error").unwrap_or(&Value::Null)]
        .into_iter()
        .any(|v| {
            ["_tag", "name"]
                .iter()
                .any(|k| v.get(k).and_then(Value::as_str) == Some("SessionNotFoundError"))
        })
}

/// Fork the source (once per intent), place the child in `backend.cwd`,
/// and bind `label` to it. The intent is kept: the launch consumes it. All
/// under the agent's state lock, so concurrent starts serialize and later
/// ones find the binding.
pub(crate) fn prepare(
    repo: &Path,
    label: &AgentLabel,
    backend: &Backend,
    superseded: Option<&Session>,
    api: &dyn Api,
) -> anyhow::Result<Session> {
    let guard = crate::agent_store::hold_state(repo, label)?;
    if let Some(s) = super::fork_child::bound_meanwhile(repo, label, Tool::OpenCode, superseded)? {
        return Ok(s);
    }
    let mut spec = load_fork_spec(repo, label)?
        .filter(|s| s.tool == Tool::OpenCode)
        .context("the OpenCode fork intent disappeared before preparation")?;
    let source = spec
        .from_session
        .clone()
        .context("an OpenCode fork intent without a source is launched fresh")?;
    let child = match super::fork_child::begin(repo, label, &mut spec, &source)? {
        Begun::Recorded(child) => child,
        Begun::Asking(asking) => asking.settle(
            api.call(backend, "session.fork", &source, Some(json!({}))),
            |reply| reply.get("id").and_then(Value::as_str),
        )?,
    };
    let child_id = SessionId::parse(&child)
        .map_err(|e| anyhow::anyhow!("OpenCode fork child `{child}` is not a session id: {e}"))?;
    let unplaced = |e: anyhow::Error| {
        e.context(format!(
            "`{label}` was not launched: fork child {child} is not confirmed in `{}`; the \
             next start retries it without forking again",
            backend.cwd.display()
        ))
    };
    api.call(
        backend,
        "session.move",
        &child,
        Some(json!({ "directory": backend.cwd })),
    )
    .map_err(|e| unplaced(e.into_inner()))?;
    let info = api
        .call(backend, "session.get", &child, None)
        .map_err(|e| unplaced(e.into_inner()))?;
    let stored = info
        .pointer("/location/directory")
        .or_else(|| info.get("directory"))
        .and_then(Value::as_str);
    if !stored.is_some_and(|d| same_dir(Path::new(d), &backend.cwd)) {
        return Err(unplaced(anyhow::anyhow!(
            "OpenCode stores it in {}",
            stored.unwrap_or("no directory")
        )));
    }
    let session =
        crate::agent_store::reserve_locked(&guard, Tool::OpenCode, superseded, || Ok(child_id))
            .with_context(|| {
                format!("`{label}` was not launched: its session could not be bound")
            })?;
    super::opencode_session::announce_bound(&guard, api, backend, label, &session.id)?;
    Ok(session)
}

pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}
