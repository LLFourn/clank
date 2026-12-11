//! agy's native hooks. `clank setup` installs one command for both events
//! clank uses, and the payload names which one ran: a SessionStart binds
//! the conversation clank launched, and the agent's own Stop of a turn the
//! model ended is carried to the monitor like Codex's, parked in the hook
//! that holds agy's loop until the verdict, then framed on agy's wire by
//! [`clank_core::harness::agy`]. A Stop past agy's continuation cap is
//! carried too, saying so, and the monitor answers it without parking:
//! agy would drop a `continue` from it. Every other event, a subagent's
//! and a Stop the person or the harness cut short, is left alone.

use clank_core::HOOK_OK_EXIT;
use clank_core::harness::agy::{self, Kind};

use super::StopHookArgs;
use super::stop_hook::{Arrived, Host};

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

pub(super) async fn run(args: StopHookArgs, host: &mut impl Host) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let hook_started = host.now_ms();
    let tool = args.tool.into();
    let raw = host.input();
    match raw.and_then(|raw| Ok((route(&raw)?, raw))) {
        Ok((Route::TurnEnd, raw)) => {
            let arrived = Arrived::fresh(raw, tool, started, hook_started);
            super::stop_hook::answer_stop(&args, arrived, host).await;
        }
        Ok((Route::SessionStart, raw)) => {
            super::stop_hook::session_start(&args, &raw).await;
            host.exit(HOOK_OK_EXIT);
        }
        Ok((Route::Ignore, _)) => host.exit(HOOK_OK_EXIT),
        Err(message) => {
            let (_, stderr) = host.streams();
            let _ = writeln!(stderr, "{message}");
            host.exit(HOOK_OK_EXIT);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "agy_hook_tests.rs"]
mod tests;
