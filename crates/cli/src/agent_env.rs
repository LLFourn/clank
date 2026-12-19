//! Env-var reads for agent context — the single CLI-side place
//! that knows about `CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`,
//! and `CLANK_AGENT`. Every command that builds `IdentityInputs`
//! goes through here.
//!
//! Each reader comes in two: the `_from_env` one a command calls,
//! which reads the running process, and an `_in` one taking an
//! [`Ambient`], which reads what its caller states. A test uses the
//! second, because the process environment cannot be set up per-test
//! — Rust runs tests in threads of one process — and because a
//! developer's shell would otherwise decide what the fixture meant.

use std::env;
use std::path::Path;

use clank_core::ids::{AgentLabel, SessionId};
use clank_core::vocab::Tool;
use clank_core::{Caller, ResolveError, resolve_agent_identity};

const ENV_CLAUDE_SESSION: &str = "CLAUDE_CODE_SESSION_ID";
const ENV_CODEX_SESSION: &str = "CODEX_THREAD_ID";
/// Grok's marker is present in tool subprocesses. Older versions did
/// not export the id; those still use the newest session dir for cwd.
const ENV_GROK_MARKER: &str = "GROK_AGENT";
pub(crate) const ENV_GROK_SESSION: &str = "GROK_SESSION_ID";
/// Exported by opencode 2.x itself into the shell of the `shell` tool it
/// runs for a session; the clank plugin blanks it everywhere else, so it
/// is present iff the shell belongs to that exact session.
const ENV_OPENCODE_SESSION: &str = "OPENCODE_SESSION_ID";
/// Exported by agy 1.5.25 into its hooks and `run_command` shells, over
/// any inherited value (observed with two sessions in one cwd).
const ENV_AGY_SESSION: &str = clank_core::harness::agy::SESSION_ENV;
pub(crate) const ENV_CLANK_AGENT: &str = "CLANK_AGENT";
/// The session a RESUMED opencode launch owns, passed by
/// `compose_launch` so the clank plugin can bootstrap its wait for
/// exactly that identity at load (opencode-wake-bootstraps-and-surfaces).
/// Unset on fresh/fork launches, where the id is unknowable until
/// opencode mints it. An ownership token, so it rides the same
/// hygiene as the other identity vars: a child must never inherit it.
pub(crate) const ENV_CLANK_BOOTSTRAP_SESSION: &str = "CLANK_BOOTSTRAP_SESSION_ID";
/// The start a launch is ([`crate::agent_store::StartAttempt`]), which its
/// session's SessionStart checks in as. An ownership token like the
/// bootstrap one: a child must never inherit another start's.
pub(crate) const ENV_CLANK_START_ATTEMPT: &str = "CLANK_START_ATTEMPT";

/// Every env var that carries an agent IDENTITY (session ids,
/// markers, the explicit label override, the bootstrap ownership
/// token). Fresh launches scrub these from the child env so an agent
/// never inherits its parent's identity; each tool re-exports its
/// own to its shells.
pub const SESSION_IDENTITY_VARS: &[&str] = &[
    ENV_CLAUDE_SESSION,
    ENV_CODEX_SESSION,
    ENV_OPENCODE_SESSION,
    ENV_GROK_MARKER,
    ENV_GROK_SESSION,
    ENV_AGY_SESSION,
    ENV_CLANK_AGENT,
    ENV_CLANK_BOOTSTRAP_SESSION,
    ENV_CLANK_START_ATTEMPT,
];

/// Everything identity comes from OUTSIDE the program: the identity
/// variables, and the two ambient facts grok's detection needs to
/// find a session directory. A test states all of it and inherits
/// nothing; the binary reads the process.
///
/// This exists because the process environment is an input like any
/// other, and a developer's shell is not a fixture: every agent
/// running inside clank exports `CLANK_AGENT`, which outranks every
/// other signal here, so any test that reached this module read the
/// room instead of its own setup.
pub(crate) trait Ambient {
    fn var(&self, key: &str) -> Option<String>;
    fn var_os(&self, key: &str) -> Option<std::ffi::OsString> {
        if let Some(value) = self.var(key) {
            Some(value.into())
        } else if key == "HOME" {
            self.home().map(std::path::PathBuf::into_os_string)
        } else {
            None
        }
    }
    fn home(&self) -> Option<std::path::PathBuf>;
    fn cwd(&self) -> Option<std::path::PathBuf>;
}

/// The real one. Named at `main`'s edges and nowhere below them.
pub(crate) struct Process;

impl Ambient for Process {
    fn var(&self, key: &str) -> Option<String> {
        env::var(key).ok()
    }
    fn var_os(&self, key: &str) -> Option<std::ffi::OsString> {
        env::var_os(key)
    }
    fn home(&self) -> Option<std::path::PathBuf> {
        env::var_os("HOME").map(std::path::PathBuf::from)
    }
    fn cwd(&self) -> Option<std::path::PathBuf> {
        env::current_dir().ok()
    }
}

/// A stated environment: what a test says, and nothing else. The
/// default states nothing at all, which is what almost every test
/// wants — it is only ever wrong by being too empty, never by being
/// the developer's shell.
/// Whose environment a tool's store is resolved in: this process's, or,
/// for an entry point a test drives with a HOME of its own, that HOME and
/// nothing else, so the developer's environment is never read.
#[derive(Debug, Clone, Copy)]
pub(crate) enum StoreCaller<'a> {
    Process,
    Home(Option<&'a std::path::Path>),
}

impl Ambient for StoreCaller<'_> {
    fn var(&self, key: &str) -> Option<String> {
        match self {
            StoreCaller::Process => Process.var(key),
            StoreCaller::Home(_) => None,
        }
    }
    fn home(&self) -> Option<std::path::PathBuf> {
        match self {
            StoreCaller::Process => Process.home(),
            StoreCaller::Home(home) => home.map(std::path::Path::to_path_buf),
        }
    }
    fn cwd(&self) -> Option<std::path::PathBuf> {
        match self {
            StoreCaller::Process => Process.cwd(),
            StoreCaller::Home(_) => None,
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct Stated {
    vars: std::collections::BTreeMap<String, String>,
    home: Option<std::path::PathBuf>,
    cwd: Option<std::path::PathBuf>,
}

#[cfg(test)]
impl Stated {
    pub(crate) fn saying(pairs: &[(&str, &str)]) -> Self {
        Self {
            vars: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }
    pub(crate) fn at(mut self, home: &std::path::Path, cwd: &std::path::Path) -> Self {
        self.home = Some(home.to_path_buf());
        self.cwd = Some(cwd.to_path_buf());
        self
    }
}

#[cfg(test)]
impl Ambient for Stated {
    fn var(&self, key: &str) -> Option<String> {
        self.vars.get(key).cloned()
    }
    fn home(&self) -> Option<std::path::PathBuf> {
        self.home.clone()
    }
    fn cwd(&self) -> Option<std::path::PathBuf> {
        self.cwd.clone()
    }
}

/// Try to detect (tool, session_id) from the env vars set by the
/// running agent. Returns `Ok(Some(...))` when exactly one of the
/// session env vars is set (the common case); `Ok(None)` when
/// none is set; `Err(ConflictingSessions)` when several are set
/// (e.g. a codex shell spawned from claude leaking
/// `CLAUDE_CODE_SESSION_ID` into the child env). Callers that
/// require a session bind the OK-None case to their own error
/// shape.
/// Pure, tool-neutral selection over the EXPLICIT session env vars
/// (codex 5395a5d): exactly one set → that tool claims the session;
/// two or more → the leak error naming every conflicting var; none →
/// `None` (marker-based fallbacks like grok run in the caller).
/// Pure so every combination is testable without touching process
/// env.
fn select_explicit_session(
    candidates: &[(&'static str, Tool, Option<String>)],
) -> Result<Option<(Tool, String)>, EnvError> {
    // A BLANK var reads as unset: environments that can only SET
    // vars, never unset them (opencode's shell creation hook), scrub
    // foreign session vars by blanking, and a blank must neither
    // claim the session nor count as a conflict.
    let set: Vec<(&'static str, Tool, &String)> = candidates
        .iter()
        .filter_map(|(var, tool, v)| v.as_ref().map(|v| (*var, *tool, v)))
        .filter(|(_, _, v)| !v.is_empty())
        .collect();
    match set.as_slice() {
        [] => Ok(None),
        [(_, tool, raw)] => Ok(Some((*tool, (*raw).clone()))),
        many => Err(EnvError::ConflictingSessions {
            vars: many
                .iter()
                .map(|(var, _, value)| (*var, (*value).clone()))
                .collect(),
        }),
    }
}

pub fn detect_session_from_env() -> Result<Option<(Tool, SessionId)>, EnvError> {
    detect_session_in(&Process)
}

/// Each harness's own session-id variable, as `clank as` reads it.
pub(crate) const SESSION_VARS: [(&str, Tool); 5] = [
    (ENV_CLAUDE_SESSION, Tool::Claude),
    (ENV_CODEX_SESSION, Tool::Codex),
    (ENV_GROK_SESSION, Tool::Grok),
    (ENV_OPENCODE_SESSION, Tool::OpenCode),
    (ENV_AGY_SESSION, Tool::Agy),
];

pub(crate) fn detect_session_in(env: &dyn Ambient) -> Result<Option<(Tool, SessionId)>, EnvError> {
    let explicit =
        select_explicit_session(&SESSION_VARS.map(|(var, tool)| (var, tool, env.var(var))))?;
    match explicit {
        Some((tool, raw)) => Ok(Some((tool, parse_session_id(&raw, tool)?))),
        // Older Grok sessions expose only a marker. Explicit session
        // ids take precedence over that fallback.
        None => {
            // Blank marker = scrubbed-by-blanking, same as the
            // explicit vars above.
            if !env.var(ENV_GROK_MARKER).is_some_and(|v| !v.is_empty()) {
                return Ok(None);
            }
            // Grok's session lives on disk, so a stated environment
            // must state the disk too — falling back to the real HOME
            // here would put the developer's sessions back in.
            // A Grok whose session can't be found is still inside a
            // harness, never a caller outside one.
            let found = match (env.home(), env.cwd()) {
                (Some(home), Some(cwd)) => grok_session_for_cwd(&home, &cwd),
                _ => None,
            };
            found
                .map(|sid| Some((Tool::Grok, sid)))
                .ok_or(EnvError::UnidentifiedSession {
                    var: ENV_GROK_MARKER,
                })
        }
    }
}

/// The running grok session for `cwd`: the newest-mtime session dir
/// under `~/.grok/sessions/<percent-encoded cwd>/` (grok groups
/// sessions by URL-encoded working directory; the live session's dir
/// is the most recently written — grok-first-class P2). `None` when
/// the group doesn't exist. Two concurrent grok sessions in one
/// directory can misresolve — `clank as` echoes the binding so the
/// user can catch and rebind.
fn grok_session_for_cwd(home: &std::path::Path, cwd: &std::path::Path) -> Option<SessionId> {
    let mut encoded = String::new();
    for b in cwd.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(b as char)
            }
            _ => encoded.push_str(&format!("%{b:02X}")),
        }
    }
    let group = home.join(".grok/sessions").join(encoded);
    let mut newest: Option<(std::time::SystemTime, SessionId)> = None;
    for entry in std::fs::read_dir(group).ok()?.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(sid) = SessionId::parse(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if newest.as_ref().is_none_or(|(t, _)| mtime > *t) {
            newest = Some((mtime, sid));
        }
    }
    newest.map(|(_, sid)| sid)
}

/// Read the explicit-override label from `CLANK_AGENT`. Empty
/// string is treated as "unset" so users can clear the override
/// with `CLANK_AGENT= clank ...`.
pub fn explicit_label_from_env() -> Result<Option<AgentLabel>, EnvError> {
    explicit_label_in(&Process)
}

pub(crate) fn explicit_label_in(env: &dyn Ambient) -> Result<Option<AgentLabel>, EnvError> {
    let Some(raw) = env.var(ENV_CLANK_AGENT) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    AgentLabel::parse(&raw)
        .map(Some)
        .map_err(|e| EnvError::InvalidLabel {
            var: ENV_CLANK_AGENT,
            value: raw,
            reason: e.to_string(),
        })
}

/// The start this process's launch is, when its environment names one.
pub(crate) fn start_attempt_in(env: &dyn Ambient) -> Option<String> {
    env.var(ENV_CLANK_START_ATTEMPT)
        .filter(|raw| !raw.is_empty())
}

fn parse_session_id(raw: &str, tool: Tool) -> Result<SessionId, EnvError> {
    SessionId::parse(raw).map_err(|e| EnvError::InvalidSessionId {
        var: match tool {
            Tool::Claude => ENV_CLAUDE_SESSION,
            Tool::Codex => ENV_CODEX_SESSION,
            Tool::Grok => ENV_GROK_SESSION,
            Tool::OpenCode => ENV_OPENCODE_SESSION,
            Tool::Agy => ENV_AGY_SESSION,
        },
        value: raw.to_string(),
        reason: e.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvError {
    /// Two or more explicit session env vars are set — tool-neutral
    /// (opencode joined the set; codex 5395a5d): almost always a var
    /// leaked from a parent shell; the caller should disambiguate
    /// (e.g. via an explicit `--tool` flag in the hook config).
    /// Carries every conflicting (var, value) for diagnostics — the
    /// user needs to know which one to expect to keep.
    ConflictingSessions { vars: Vec<(&'static str, String)> },
    InvalidSessionId {
        var: &'static str,
        value: String,
        reason: String,
    },
    InvalidLabel {
        var: &'static str,
        value: String,
        reason: String,
    },
    /// A harness marker is set, but its session can't be identified.
    UnidentifiedSession { var: &'static str },
}

impl std::fmt::Display for EnvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnvError::ConflictingSessions { vars } => {
                let listing = vars
                    .iter()
                    .map(|(var, value)| format!("{var}={value:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(
                    f,
                    "multiple session env vars are set ({listing}) — ambiguous. \
                     One probably leaked from a parent shell; restart the inner \
                     agent or pass --tool explicitly."
                )
            }
            EnvError::InvalidSessionId { var, value, reason } => {
                write!(f, "{var}={value:?} is not a valid session id: {reason}")
            }
            EnvError::InvalidLabel { var, value, reason } => {
                write!(f, "{var}={value:?} is not a valid agent label: {reason}")
            }
            EnvError::UnidentifiedSession { var } => {
                write!(f, "{var} is set, but its session can't be identified")
            }
        }
    }
}

impl std::error::Error for EnvError {}

/// Who the invoking CLI command is: the agent bound to its harness
/// session, or, outside any session, the `CLANK_AGENT` override.
/// Used by `clank auto`, `clank wait`, `clank doctor` and every
/// other command that acts as an agent.
///
/// Inside a session, `CLANK_AGENT` is not consulted: a shared Codex
/// app-server daemon hands every session it serves the variable of
/// the pane that started it. Malformed or conflicting session
/// variables are an error, never a reason to fall back to the name.
pub fn resolve_identity_from_env(repo: &Path) -> anyhow::Result<AgentLabel> {
    resolve_identity_in(repo, &Process)
}

pub(crate) fn resolve_identity_in(repo: &Path, env: &dyn Ambient) -> anyhow::Result<AgentLabel> {
    match identify_in(repo, env)? {
        Identity::Agent(label) => Ok(label),
        Identity::Absent => Err(no_session()),
    }
}

fn no_session() -> anyhow::Error {
    anyhow::anyhow!(
        "no session detected — pass --author <label>, set CLANK_AGENT, \
         or run inside claude/codex/grok/opencode/agy"
    )
}

/// Who a command is running as, where a person at a shell is an
/// acceptable answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Identity {
    /// No harness session variable and no `CLANK_AGENT`: no agent is
    /// running this command.
    Absent,
    Agent(AgentLabel),
}

/// [`resolve_identity_in`], telling a caller with no identity at all
/// from one whose identity fails to resolve. Every resolver failure is
/// an error, never [`Identity::Absent`]: an agent whose session
/// variable is malformed, ambiguous or unbound is still an agent.
pub(crate) fn identify_in(repo: &Path, env: &dyn Ambient) -> anyhow::Result<Identity> {
    match seat_in(repo, env)? {
        Seat::Absent => Ok(Identity::Absent),
        Seat::Named(label) | Seat::Bound(label) => Ok(Identity::Agent(label)),
        Seat::Unbound { tool, id, .. } => Err(anyhow::anyhow!(
            "no agent is bound to {tool} session {sid} in this repo — run \
             `clank as <label>` first (inside this session) or `clank init` \
             to bootstrap",
            tool = tool.as_str(),
            sid = id.as_str(),
        )),
    }
}

/// Where a command runs from, before any command decides what that
/// means for it. Malformed or conflicting session variables and an
/// unreadable binding store are errors, not a seat.
#[derive(Debug)]
pub(crate) enum Seat {
    /// No harness session and no `CLANK_AGENT`.
    Absent,
    /// Outside any session, named by `CLANK_AGENT`.
    Named(AgentLabel),
    /// A harness session bound to this agent.
    Bound(AgentLabel),
    /// A harness session no readable binding in this repo holds.
    /// `unreadable` is an agent record that could not be read, which
    /// may be this session's own binding.
    Unbound {
        tool: Tool,
        id: SessionId,
        unreadable: Option<anyhow::Error>,
    },
}

pub(crate) fn seat_in(repo: &Path, env: &dyn Ambient) -> anyhow::Result<Seat> {
    let detected = detect_session_in(env)?;
    let caller = match &detected {
        Some((tool, id)) => Caller::Session { tool: *tool, id },
        None => match explicit_label_in(env)? {
            None => return Ok(Seat::Absent),
            named => Caller::Outside { named },
        },
    };
    let scan = crate::agent_store::identity::scan(repo)?;
    Ok(match resolve_agent_identity(&caller, &scan.bindings) {
        Ok(label) if detected.is_some() => Seat::Bound(label),
        Ok(label) => Seat::Named(label),
        Err(ResolveError::NoSession) => Seat::Absent,
        Err(ResolveError::NoAgentForSession { session_id, tool }) => Seat::Unbound {
            tool,
            id: session_id,
            unreadable: scan.unreadable,
        },
    })
}

/// What an explicit `--author` is held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExplicitAuthor {
    /// Taken as given; the environment is not read.
    Taken,
    /// Refused when it names an agent other than the one the calling
    /// session is bound to.
    MatchesBinding,
}

/// The agent a command acts for: `--author` (held to `explicit`), else
/// the calling session's binding, else the `CLANK_AGENT` override
/// outside any session. An unbound session or no caller at all is
/// refused, never guessed, and so is a session whose binding may be
/// the one that could not be read.
pub(crate) fn resolve_author_in(
    repo: &Path,
    author: Option<&str>,
    explicit: ExplicitAuthor,
    env: &dyn Ambient,
) -> anyhow::Result<AgentLabel> {
    let author = author
        .map(|raw| {
            AgentLabel::parse(raw).map_err(|e| anyhow::anyhow!("invalid --author `{raw}`: {e}"))
        })
        .transpose()?;
    if let (Some(label), ExplicitAuthor::Taken) = (&author, explicit) {
        return Ok(label.clone());
    }
    match (author, seat_in(repo, env)?) {
        (
            _,
            Seat::Unbound {
                tool,
                id,
                unreadable: Some(e),
            },
        ) => Err(e.context(format!(
            "cannot tell which agent {tool} session {sid} is bound to",
            tool = tool.as_str(),
            sid = id.as_str(),
        ))),
        (Some(given), Seat::Bound(bound)) if given != bound => Err(anyhow::anyhow!(
            "--author `{given}` but this session is bound to `{bound}` — \
             drop --author to write as `{bound}`"
        )),
        (Some(given), _) => Ok(given),
        (None, Seat::Named(label) | Seat::Bound(label)) => Ok(label),
        (None, Seat::Absent) => Err(anyhow::anyhow!(
            "no agent session detected — pass --author <agent>, or run \
             `clank as <agent>` inside the agent's session"
        )),
        (None, Seat::Unbound { tool, id, .. }) => Err(anyhow::anyhow!(
            "no agent is bound to {tool} session {sid} in this repo — run \
             `clank as <agent>` (inside this session) or pass --author <agent>",
            tool = tool.as_str(),
            sid = id.as_str(),
        )),
    }
}

/// A hook's identity: the agent bound to the session its stdin names.
/// The hook's environment never decides it (see
/// [`resolve_identity_in`]); only a SessionStart may bind, through
/// [`session_start`].
pub(crate) fn resolve_identity_for_hook_in(
    repo: &Path,
    tool: Tool,
    session_id: &SessionId,
) -> anyhow::Result<AgentLabel> {
    bound_agent(repo, tool, session_id)?.ok_or_else(|| anyhow::anyhow!(
        "no agent set up for {tool} session {session_id} — run `clank as <label>` (inside this session) to bootstrap"
    ))
}

/// The agent bound to this session, if any.
pub(crate) fn bound_agent(
    repo: &Path,
    tool: Tool,
    session_id: &SessionId,
) -> anyhow::Result<Option<AgentLabel>> {
    Ok(crate::agent_store::identity::bindings(repo, true)?
        .into_iter()
        .find(|(_, s)| s.tool == tool && &s.id == session_id)
        .map(|(label, _)| label))
}

/// What a SessionStart does with its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Start {
    /// Already bound: identified by that binding, which stays as it is.
    Bound(AgentLabel),
    /// Unbound, and launched as this agent: bind it.
    Bootstrap(AgentLabel),
    /// Unbound, with no launch it can be tied to: it stays unbound
    /// until `clank as`.
    Unbound,
    /// This id is bound under another tool, so this hook's entry point
    /// isn't its provider. It is neither identified nor bootstrapped:
    /// the bind would move that other binding.
    HeldElsewhere,
}

/// Decide a SessionStart arriving through `tool`'s hook. `launched_as`
/// comes from a hook whose environment is its own session's launch, and
/// is `None` wherever that can't be established. An unbound session may
/// take a label, replacing another session's binding, only through it,
/// and only when the roster runs that agent on `tool`: the binding is
/// recorded under the tool this lookup searched. A Grok running
/// Claude-compatible hooks is therefore not bootstrapped here, since
/// nothing in the call establishes the real provider; Grok's native hook
/// binds it.
pub(crate) fn session_start(
    repo: &Path,
    tool: Tool,
    session_id: &SessionId,
    launched_as: Option<&AgentLabel>,
) -> anyhow::Result<Start> {
    let agent_configs = crate::agent_store::identity::bindings(repo, true)?;
    if let Some(label) = agent_configs
        .iter()
        .find(|(_, s)| s.tool == tool && &s.id == session_id)
        .map(|(l, _)| l.clone())
    {
        return Ok(Start::Bound(label));
    }
    if agent_configs.iter().any(|(_, s)| &s.id == session_id) {
        return Ok(Start::HeldElsewhere);
    }
    let Some(label) = launched_as else {
        return Ok(Start::Unbound);
    };
    let rostered = crate::agent_store::identity::tool(repo, label)?;
    Ok(if rostered == tool {
        Start::Bootstrap(label.clone())
    } else {
        Start::Unbound
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seam has to carry what a test SAYS, not merely refuse what
    /// the shell holds: an empty environment and a stated one must
    /// give different answers, or the tests below prove nothing.
    #[test]
    fn a_stated_environment_is_the_only_one_read() {
        assert_eq!(explicit_label_in(&Stated::default()).unwrap(), None);
        assert_eq!(
            explicit_label_in(&Stated::saying(&[(ENV_CLANK_AGENT, "codex")]))
                .unwrap()
                .map(|l| l.as_str().to_string()),
            Some("codex".to_string()),
            "the override still wins — through the seam, from the fixture"
        );
        assert_eq!(
            explicit_label_in(&Stated::saying(&[(ENV_CLANK_AGENT, "")])).unwrap(),
            None,
            "blank still clears the override"
        );
        assert_eq!(detect_session_in(&Stated::default()).unwrap(), None);
        let sid = "11111111-2222-3333-4444-555555555555";
        assert_eq!(
            detect_session_in(&Stated::saying(&[(ENV_CODEX_SESSION, sid)]))
                .unwrap()
                .map(|(tool, s)| (tool, s.as_str().to_string())),
            Some((Tool::Codex, sid.to_string()))
        );
    }

    /// Grok's session lives on disk, so a stated environment must
    /// state the disk too. Falling back to the real `HOME` or cwd
    /// here would put the developer's own grok sessions back into
    /// the fixture (codex on 5607750).
    #[test]
    fn grok_detection_reads_the_stated_disk_not_the_developers() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let sid = "11111111-2222-3333-4444-555555555555";
        let encoded: String = cwd
            .path()
            .to_string_lossy()
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect();
        std::fs::create_dir_all(home.path().join(".grok/sessions").join(&encoded).join(sid))
            .unwrap();

        let marked = || Stated::saying(&[(ENV_GROK_MARKER, "1")]);
        assert_eq!(
            detect_session_in(&marked().at(home.path(), cwd.path()))
                .unwrap()
                .map(|(tool, s)| (tool, s.as_str().to_string())),
            Some((Tool::Grok, sid.to_string())),
            "the stated disk is where the session is found"
        );
        assert_eq!(
            detect_session_in(&marked()),
            Err(EnvError::UnidentifiedSession {
                var: ENV_GROK_MARKER
            }),
            "no stated home and cwd finds no session — not the real ones"
        );
    }

    #[test]
    fn grok_explicit_session_id_beats_the_newest_directory_fallback() {
        let sid = "01a0dd00-5b0f-7dc0-b418-24054b5112cf";
        let detected = detect_session_in(&Stated::saying(&[
            (ENV_GROK_MARKER, "1"),
            (ENV_GROK_SESSION, sid),
        ]))
        .unwrap();
        assert_eq!(detected, Some((Tool::Grok, SessionId::parse(sid).unwrap())));
    }

    fn cands(
        claude: Option<&str>,
        codex: Option<&str>,
        opencode: Option<&str>,
    ) -> Vec<(&'static str, Tool, Option<String>)> {
        vec![
            (ENV_CLAUDE_SESSION, Tool::Claude, claude.map(str::to_owned)),
            (ENV_CODEX_SESSION, Tool::Codex, codex.map(str::to_owned)),
            (
                ENV_OPENCODE_SESSION,
                Tool::OpenCode,
                opencode.map(str::to_owned),
            ),
        ]
    }

    #[test]
    fn selector_claims_each_single_tool() {
        // Pure over the candidates — no process env (codex 5395a5d).
        for (c, x, o, want) in [
            (Some("a-claude-id"), None, None, Tool::Claude),
            (None, Some("a-codex-id"), None, Tool::Codex),
            (None, None, Some("ses_0123456789ab"), Tool::OpenCode),
        ] {
            let got = select_explicit_session(&cands(c, x, o)).unwrap().unwrap();
            assert_eq!(got.0, want);
        }
        assert!(
            select_explicit_session(&cands(None, None, None))
                .unwrap()
                .is_none(),
            "none set defers to marker fallbacks"
        );
    }

    #[test]
    fn selector_treats_blank_vars_as_unset() {
        // Scrub-by-blanking: opencode's shell creation hook can only SET
        // vars, so the clank plugin blanks foreign session vars. A
        // blank neither claims the session nor conflicts.
        let out = select_explicit_session(&[
            ("CLAUDE_CODE_SESSION_ID", Tool::Claude, Some(String::new())),
            ("CODEX_THREAD_ID", Tool::Codex, None),
            (
                "OPENCODE_SESSION_ID",
                Tool::OpenCode,
                Some("ses_039d60658ffe0RPgue3noZ0Qqf".into()),
            ),
        ]);
        assert_eq!(
            out.unwrap(),
            Some((Tool::OpenCode, "ses_039d60658ffe0RPgue3noZ0Qqf".into()))
        );
        let out = select_explicit_session(&[
            ("CLAUDE_CODE_SESSION_ID", Tool::Claude, Some(String::new())),
            ("CODEX_THREAD_ID", Tool::Codex, Some(String::new())),
            ("OPENCODE_SESSION_ID", Tool::OpenCode, None),
        ]);
        assert_eq!(out.unwrap(), None);
    }

    #[test]
    fn selector_conflicts_name_every_var() {
        // Every pair + the three-way: the error lists exactly the
        // conflicting vars — never a claude/codex-shaped mislabel of
        // an opencode id (codex 5395a5d).
        type Case<'a> = (
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a str>,
            &'a [&'a str],
        );
        let pairs: [Case; 4] = [
            (
                Some("c"),
                Some("x"),
                None,
                &[ENV_CLAUDE_SESSION, ENV_CODEX_SESSION],
            ),
            (
                Some("c"),
                None,
                Some("ses_1234567890"),
                &[ENV_CLAUDE_SESSION, ENV_OPENCODE_SESSION],
            ),
            (
                None,
                Some("x"),
                Some("ses_1234567890"),
                &[ENV_CODEX_SESSION, ENV_OPENCODE_SESSION],
            ),
            (
                Some("c"),
                Some("x"),
                Some("ses_1234567890"),
                &[ENV_CLAUDE_SESSION, ENV_CODEX_SESSION, ENV_OPENCODE_SESSION],
            ),
        ];
        for (c, x, o, want_vars) in pairs {
            let err = select_explicit_session(&cands(c, x, o)).unwrap_err();
            let EnvError::ConflictingSessions { vars } = err else {
                panic!("expected ConflictingSessions");
            };
            let got: Vec<&str> = vars.iter().map(|(v, _)| *v).collect();
            assert_eq!(got, want_vars);
        }
    }

    fn repo_binding(pairs: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .arg(dir.path())
                .status()
                .unwrap()
                .success()
        );
        for (label, sid) in pairs {
            crate::agent_store::bind_session_to_agent(
                dir.path(),
                &AgentLabel::parse(label).unwrap(),
                Tool::Codex,
                &SessionId::parse(sid).unwrap(),
            )
            .unwrap();
        }
        dir
    }

    const R: &str = "01a16cdd-5f28-7bd2-b895-7122737638ce";
    const P: &str = "01a16cfb-9a15-7801-a3de-671cc0308ebb";
    const U: &str = "01a16cfc-2e23-7352-875f-d74f16dc1305";

    /// story-short, 2026-10-24: painter's commands ran in the shared codex
    /// daemon, whose `CLANK_AGENT=codex` was inherited from another pane.
    /// The session's binding names it; the inherited name never does.
    #[test]
    fn a_bound_session_is_its_binding_whatever_it_inherited() {
        let dir = repo_binding(&[("codex", R), ("painter", P)]);
        for (sid, who) in [(P, "painter"), (R, "codex")] {
            let env = Stated::saying(&[(ENV_CLANK_AGENT, "codex"), (ENV_CODEX_SESSION, sid)]);
            assert_eq!(resolve_identity_in(dir.path(), &env).unwrap().as_str(), who);
            let id = SessionId::parse(sid).unwrap();
            assert_eq!(
                resolve_identity_for_hook_in(dir.path(), Tool::Codex, &id)
                    .unwrap()
                    .as_str(),
                who
            );
        }
    }

    /// agy 1.5.25 gave two conversations started in one cwd, each under
    /// a stale inherited `ANTIGRAVITY_CONVERSATION_ID`, their own ids in
    /// their shells. Each resolves to its own binding from that variable,
    /// whatever `CLANK_AGENT` the pane inherited, and an agy id beside
    /// another harness's is the usual leak error.
    #[test]
    fn two_agy_conversations_in_one_cwd_are_each_their_own_agent() {
        let dir = repo_binding(&[]);
        let a = "c2af3c87-88d6-4a22-8aad-8e9c48226337";
        let b = "dda4825c-730d-4243-820f-af56da8cd175";
        for (label, sid) in [("sky", a), ("sea", b)] {
            crate::agent_store::bind_session_to_agent(
                dir.path(),
                &AgentLabel::parse(label).unwrap(),
                Tool::Agy,
                &SessionId::parse(sid).unwrap(),
            )
            .unwrap();
        }
        for (sid, who) in [(a, "sky"), (b, "sea")] {
            let env = Stated::saying(&[(ENV_CLANK_AGENT, "sky"), (ENV_AGY_SESSION, sid)])
                .at(dir.path(), dir.path());
            assert_eq!(
                detect_session_in(&env)
                    .unwrap()
                    .map(|(t, id)| (t, id.as_str().to_string())),
                Some((Tool::Agy, sid.to_string()))
            );
            assert_eq!(resolve_identity_in(dir.path(), &env).unwrap().as_str(), who);
        }
        let leaked = Stated::saying(&[(ENV_AGY_SESSION, a), (ENV_CODEX_SESSION, R)]);
        assert!(matches!(
            detect_session_in(&leaked),
            Err(EnvError::ConflictingSessions { .. })
        ));
    }

    /// An unbound session is nobody, whatever it inherited, until
    /// `clank as`; and malformed or conflicting session variables are an
    /// error, not a reason to fall back to the name.
    #[test]
    fn an_inherited_name_never_identifies_a_session() {
        let dir = repo_binding(&[("codex", R)]);
        let refused = [
            (
                Stated::saying(&[(ENV_CLANK_AGENT, "codex"), (ENV_CODEX_SESSION, U)]),
                "no agent is bound",
            ),
            (
                Stated::saying(&[
                    (ENV_CLANK_AGENT, "codex"),
                    (ENV_CODEX_SESSION, "not/a/session"),
                ]),
                "is not a valid session id",
            ),
            (
                Stated::saying(&[
                    (ENV_CLANK_AGENT, "codex"),
                    (ENV_CODEX_SESSION, R),
                    (ENV_CLAUDE_SESSION, U),
                ]),
                "multiple session env vars",
            ),
        ];
        for (env, why) in refused {
            let err = format!("{:#}", resolve_identity_in(dir.path(), &env).unwrap_err());
            assert!(err.contains(why), "{err}");
        }
        let id = SessionId::parse(U).unwrap();
        assert!(resolve_identity_for_hook_in(dir.path(), Tool::Codex, &id).is_err());
    }

    /// Outside any session, CLANK_AGENT is the manual override it always
    /// was.
    #[test]
    fn outside_a_session_the_name_is_the_override() {
        let dir = repo_binding(&[("codex", R)]);
        let env = Stated::saying(&[(ENV_CLANK_AGENT, "zoe")]);
        assert_eq!(
            resolve_identity_in(dir.path(), &env).unwrap().as_str(),
            "zoe"
        );
        assert!(resolve_identity_in(dir.path(), &Stated::default()).is_err());
    }

    /// `events` acts for whichever inbox `--author` names, so its
    /// explicit author is taken without reading the environment; only
    /// an omitted one falls to the binding.
    #[test]
    fn a_taken_author_is_not_held_to_the_session() {
        let dir = repo_binding(&[("codex", R)]);
        let taken = |author, env: &Stated| {
            resolve_author_in(dir.path(), author, ExplicitAuthor::Taken, env)
                .map(|l| l.as_str().to_string())
        };
        let bound = Stated::saying(&[(ENV_CODEX_SESSION, R)]);
        assert_eq!(taken(Some("zoe"), &bound).unwrap(), "zoe");
        assert_eq!(taken(None, &bound).unwrap(), "codex");
        let broken = Stated::saying(&[(ENV_CODEX_SESSION, "not/a/session")]);
        assert_eq!(taken(Some("zoe"), &broken).unwrap(), "zoe");
        assert!(taken(None, &broken).is_err());
    }

    fn roster(
        repo: &Path,
        label: &str,
        tool: Tool,
        role: crate::cli::teams_config::RosterRole,
    ) -> AgentLabel {
        let label = AgentLabel::parse(label).unwrap();
        crate::cli::agent::add_repo_roster_agent(
            repo,
            &label,
            crate::cli::teams_config::AgentDescription {
                tool,
                launch: None,
                initial_prompt: None,
            },
            role,
        )
        .unwrap();
        label
    }

    /// A SessionStart keeps a bound session's label, bootstraps an unbound
    /// one only from a launch label, and otherwise leaves it unbound.
    #[test]
    fn session_start_binds_only_an_unbound_launch() {
        use crate::cli::teams_config::RosterRole::{Commit, Master};
        let dir = repo_binding(&[("codex", R)]);
        let codex = roster(dir.path(), "codex", Tool::Codex, Master);
        let painter = roster(dir.path(), "painter", Tool::Codex, Commit);
        let r = SessionId::parse(R).unwrap();
        let u = SessionId::parse(U).unwrap();
        let start = |id: &SessionId, launched: Option<&AgentLabel>| {
            session_start(dir.path(), Tool::Codex, id, launched).unwrap()
        };
        assert_eq!(start(&r, Some(&painter)), Start::Bound(codex));
        assert_eq!(start(&u, Some(&painter)), Start::Bootstrap(painter));
        assert_eq!(start(&u, None), Start::Unbound);
    }

    /// The binding is looked up and recorded under the hook's tool, so a
    /// launch label for an agent the roster runs on another tool can't
    /// bootstrap: whichever label is inherited, a Claude-compatible Grok
    /// start binds nothing.
    #[test]
    fn a_launch_on_another_tool_is_not_bootstrapped() {
        use crate::cli::teams_config::RosterRole::{Commit, Master};
        let dir = repo_binding(&[("codex", R)]);
        let grok = roster(dir.path(), "grok", Tool::Grok, Master);
        let codex = roster(dir.path(), "codex", Tool::Codex, Commit);
        let u = SessionId::parse(U).unwrap();
        for launched in [&grok, &codex] {
            assert_eq!(
                session_start(dir.path(), Tool::Claude, &u, Some(launched)).unwrap(),
                Start::Unbound,
                "{launched}"
            );
        }
    }

    /// An id already bound under another tool is no fresh session for
    /// this entry point: a matching launch label still doesn't move it.
    #[test]
    fn an_id_held_under_another_tool_is_not_bootstrapped() {
        use crate::cli::teams_config::RosterRole::{Commit, Master};
        let dir = repo_binding(&[("codex", R)]);
        roster(dir.path(), "codex", Tool::Codex, Master);
        let claude = roster(dir.path(), "claude", Tool::Claude, Commit);
        let r = SessionId::parse(R).unwrap();
        assert_eq!(
            session_start(dir.path(), Tool::Claude, &r, Some(&claude)).unwrap(),
            Start::HeldElsewhere
        );
    }

    /// A Grok marker whose session can't be found is a harness that can't
    /// say who it is, not a caller outside one.
    #[test]
    fn an_unfound_grok_session_is_not_outside() {
        let dir = repo_binding(&[("codex", R)]);
        let home = tempfile::tempdir().unwrap();
        for env in [
            Stated::saying(&[(ENV_GROK_MARKER, "1"), (ENV_CLANK_AGENT, "codex")]),
            Stated::saying(&[(ENV_GROK_MARKER, "1"), (ENV_CLANK_AGENT, "codex")])
                .at(home.path(), dir.path()),
        ] {
            let err = format!("{:#}", resolve_identity_in(dir.path(), &env).unwrap_err());
            assert!(err.contains("can't be identified"), "{err}");
        }
    }
}
