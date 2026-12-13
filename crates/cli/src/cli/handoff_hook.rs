//! A native Stop that hands off ([`clank_core::harness::Stop::Handoff`]):
//! the harness's hook reports it to the monitor, which knows from its own
//! registrations whether the session's background `clank wait` runs and
//! decides whether the agent is asked for one; this frames the answer on
//! the harness's wire within a fixed budget, never parking.

use std::path::Path;

use clank_core::{AgentLabel, HookOutcome, Tool};

use super::turn_wire::{Frame, Report, WireVerdict};
use crate::agent_store::binding_matches;

/// Routing and the monitor exchange share this budget from hook entry.
pub(super) const HANDOFF_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// The runner starts its clock before this binary enters the hook. Leave
/// ten seconds for process startup and framing, in addition to the entire
/// exchange and its bounded cooperative child shutdown. Installation and
/// validation use this same ceiling; a five-second runner cannot carry it.
pub(super) const RUNNER_TIMEOUT_SECS: u64 =
    HANDOFF_BUDGET.as_secs() + super::stop_hook::ABANDON_GRACE.as_secs() + 10;

pub(super) fn remaining_budget(elapsed: std::time::Duration) -> std::time::Duration {
    HANDOFF_BUDGET.saturating_sub(elapsed)
}

/// Unix ms by which a hook that started at `hook_started` must have its
/// answer.
pub(super) fn deadline(hook_started: clank_core::turn_policy::Ms) -> clank_core::turn_policy::Ms {
    hook_started.saturating_add(HANDOFF_BUDGET.as_millis() as u64)
}

/// Carry a routed Stop's `report` for `label` through a child `spawner`
/// starts, and write the answer on the report's harness's wire within
/// `budget`, while the report's session still holds the label.
pub(super) async fn hand_off(
    spawner: &dyn super::stop_hook::Spawn,
    repo: &Path,
    label: &AgentLabel,
    report: Report,
    budget: std::time::Duration,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) {
    carry(spawner, repo, label, report, budget)
        .await
        .answer(repo, label, out, err)
        .await;
}

/// A handed-off Stop's verdict, carried and not yet written.
pub(super) struct Carried {
    tool: Tool,
    session: String,
    carried: Result<(Frame, super::stop_hook::OwnedWait), Frame>,
}

/// The first half of [`hand_off`], which is all that needs `spawner`.
pub(super) async fn carry(
    spawner: &dyn super::stop_hook::Spawn,
    repo: &Path,
    label: &AgentLabel,
    report: Report,
    budget: std::time::Duration,
) -> Carried {
    let tool = report.tool();
    let session = report.session().as_str().to_string();
    let carried = super::stop_hook::carry(spawner, repo, label, &session, report, budget).await;
    Carried {
        tool,
        session,
        carried,
    }
}

impl Carried {
    /// The second half of [`hand_off`]: the verdict written out.
    pub(super) async fn answer(
        self,
        repo: &Path,
        label: &AgentLabel,
        out: &mut dyn std::io::Write,
        err: &mut dyn std::io::Write,
    ) {
        let Carried {
            tool,
            session,
            carried,
        } = self;
        super::stop_hook::emit_carried(carried, |frame| {
            print(
                tool,
                &still_bound(repo, label, tool, &session, frame.clone()),
                out,
                err,
            )
        })
        .await;
    }
}

/// Write `frame` on `tool`'s wire: how writing its decision went, or
/// `None` when it has none.
pub(super) fn print(
    tool: Tool,
    frame: &Frame,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> Option<std::io::Result<()>> {
    let (decision, diagnostic) = wire(tool, frame);
    if let Some(diagnostic) = diagnostic {
        let _ = writeln!(err, "{diagnostic}");
    }
    decision.map(|decision| {
        writeln!(out, "{decision}")?;
        out.flush()
    })
}

/// The monitor's answer as it is about to be written, while `session`
/// of `tool` still holds the label: one authorized for a binding replaced
/// while it was in transit is not this session's.
pub(super) fn still_bound(
    repo: &Path,
    label: &AgentLabel,
    tool: Tool,
    session: &str,
    frame: Frame,
) -> Frame {
    match binding_matches(repo, label, tool, session) {
        true => frame,
        false => Frame::bare(WireVerdict::Silent {
            why: clank_core::SilentReason::StaleBinding,
        }),
    }
}

/// `tool`'s wire for a verdict: a request for the wait, or a check-in,
/// continues the Stop with its reason; so does a handoff left unanswered,
/// with the request for the wait, whose own attach asks the monitor what
/// the Stop could not; a diagnostic goes to stderr; anything else says
/// nothing.
pub(super) fn wire(tool: Tool, frame: &Frame) -> (Option<String>, Option<String>) {
    let adapter = clank_core::harness::of(tool);
    let continued = |reason: &str| {
        adapter
            .answer(&HookOutcome::Continue {
                reason: reason.to_string(),
            })
            .write
            .map(|(_, text)| text)
    };
    match &frame.verdict {
        WireVerdict::Notify | WireVerdict::Deliver { .. } => (
            continued(frame.rendered.as_deref().unwrap_or_default()),
            None,
        ),
        WireVerdict::Unanswered { .. } => (adapter.arm_wait().and_then(continued), None),
        WireVerdict::Silent { .. } => (None, None),
        WireVerdict::Diagnostic { message } => (
            None,
            Some(format!(
                "clank: {} lifecycle unavailable: {message}. Pending work remains intact; check \
                 setup or use `clank auto off` for manual operation.",
                adapter.name
            )),
        ),
        other => (
            None,
            Some(format!(
                "clank: {} lifecycle got a verdict it cannot frame: {other:?}",
                adapter.name
            )),
        ),
    }
}
