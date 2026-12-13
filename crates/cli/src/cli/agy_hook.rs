//! agy's native hooks. `clank setup` installs one command for both events
//! clank uses, and the payload names which one ran: a SessionStart binds
//! the conversation clank launched, and the agent's own Stop of a turn the
//! model ended is a handoff ([`super::handoff_hook`]): reported to the
//! monitor and answered at once, never parked, asking the agent for its
//! background `clank wait` when the monitor holds none. A Stop past agy's
//! continuation cap is carried too, saying so, and is answered with
//! nothing: agy would drop a `continue` from it. Every other event, a
//! subagent's and a Stop the person or the harness cut short, is left
//! alone.

use std::path::{Path, PathBuf};

use clank_core::harness::agy::{self, Kind};
use clank_core::turn_policy::{Ms, TaskSnapshot};
use clank_core::{AgentLabel, HOOK_OK_EXIT, Tool};

use super::StopHookArgs;
use super::stop_hook::Host;
use super::turn_wire::{Frame, Report, WireVerdict};

/// What clank does with one native event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    SessionStart,
    TurnEnd,
    Ignore,
}

pub(super) fn route(raw: &str) -> Result<Route, String> {
    Ok(match agy::parse(raw.as_bytes())?.kind() {
        Kind::SessionStart => Route::SessionStart,
        Kind::TurnEnd | Kind::Capped => Route::TurnEnd,
        Kind::Subagent | Kind::Other => Route::Ignore,
    })
}

/// Answer the native event on `host`'s stdin, or the parked Stop an earlier
/// build handed over, carrying a turn end's report through a child the
/// host starts.
pub(super) async fn run(args: StopHookArgs, host: &mut impl Host) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let arrived = match args.handoff.as_deref() {
        Some(path) => handed_over(path),
        None => host.input().map(|raw| (raw, host.now_ms())),
    };
    match arrived.and_then(|(raw, hook_started)| Ok((route(&raw)?, raw, hook_started))) {
        Ok((Route::TurnEnd, raw, hook_started)) => {
            match turn_end(args.repo.as_deref(), &raw, hook_started) {
                Ok(Some((repo, label, report))) => {
                    let carried = super::handoff_hook::carry(
                        host.spawner(),
                        &repo,
                        &label,
                        report,
                        super::handoff_hook::remaining_budget(started.elapsed()),
                    )
                    .await;
                    let (out, err) = host.streams();
                    carried.answer(&repo, &label, out, err).await;
                }
                Ok(None) => {}
                Err(message) => {
                    let (out, err) = host.streams();
                    super::handoff_hook::print(
                        Tool::Agy,
                        &Frame::bare(WireVerdict::Diagnostic { message }),
                        out,
                        err,
                    );
                }
            }
            host.exit(HOOK_OK_EXIT);
        }
        Ok((Route::SessionStart, raw, _)) => {
            super::stop_hook::session_start(&args, &raw).await;
            host.exit(HOOK_OK_EXIT);
        }
        Ok((Route::Ignore, ..)) => host.exit(HOOK_OK_EXIT),
        Err(message) => {
            let (_, stderr) = host.streams();
            let _ = writeln!(stderr, "{message}");
            host.exit(HOOK_OK_EXIT);
        }
    }
    Ok(())
}

/// A Stop an earlier build parked and handed over when this one was
/// installed: its payload, and when its hook started.
fn handed_over(path: &Path) -> Result<(String, Ms), String> {
    let handoff = super::hook_handoff::Handoff::take(path)?;
    let hook_started = match &handoff.report {
        Report::TurnEnd { stop, .. } | Report::Compacted { stop, .. } => stop.hook_started,
        _ => None,
    };
    Ok((
        handoff.input,
        hook_started.unwrap_or_else(super::turn_custody::now_ms),
    ))
}

/// The repo, label and report a turn-end Stop of `raw` hands off for,
/// or `None` outside a clank repository.
fn turn_end(
    explicit: Option<&Path>,
    raw: &str,
    hook_started: Ms,
) -> Result<Option<(PathBuf, AgentLabel, Report)>, String> {
    let event = agy::parse(raw.as_bytes())?;
    let repo = match explicit {
        Some(p) => super::resolve_repo(Some(p)),
        None => super::resolve_cwd_repo(&event.cwd),
    }
    .map_err(|e| format!("hook: {e:#}"))?;
    if !repo.join(".clank").is_dir() {
        return Ok(None);
    }
    let label =
        crate::agent_env::resolve_identity_for_hook_in(&repo, Tool::Agy, &event.conversation_id)
            .map_err(|e| format!("{e:#}"))?;
    Ok(Some((repo, label, report(&event, hook_started))))
}

/// What a turn-end Stop reports: where it sits in the agent's record, and
/// whether agy would drop a continuation of it. agy lists no tasks.
fn report(event: &agy::Event, hook_started: Ms) -> Report {
    let place = super::wake_repeat::place(
        Tool::Agy,
        event.transcript_path.as_deref().map(Path::new),
        None,
    );
    Report::Handoff {
        tool: Tool::Agy,
        session: event.conversation_id.clone(),
        continued: event.continued(),
        tasks: TaskSnapshot::Unavailable,
        hook_started: Some(hook_started),
        deadline: super::handoff_hook::deadline(hook_started),
        place: Some(place),
        capped: event.kind() == Kind::Capped,
    }
}

#[cfg(test)]
#[path = "agy_hook_tests.rs"]
mod tests;
