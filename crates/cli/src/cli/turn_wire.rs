//! The frames a turn travels in: the report a provider hook's `clank wait`
//! child carries in its hello, the verdicts the monitor answers with, and
//! the one delivery result the child forwards on the same connection.

use clank_core::turn_policy::{
    ChildReport, Ms, Portion, PresentationId, TaskSnapshot, TurnEndReport, TurnPlace,
};
use clank_core::{HookOutcome, SessionId, SilentReason, Tool};

/// The `deadline` a report names when its hook has none: a Claude or Codex
/// Stop holds its wait until its harness ends it. It is the largest value
/// the field holds, so a monitor of a build that predates it never expires
/// such a report either.
pub(crate) const NO_DEADLINE: Ms = Ms::MAX;

/// What a hook reports to the monitor.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "report", rename_all = "snake_case")]
pub(crate) enum Report {
    TurnEnd {
        stop: TurnEndReport,
        /// Unix ms past which the hook can no longer hold its wait, or
        /// [`NO_DEADLINE`].
        deadline: Ms,
        /// What the Stop proves about the questions the agent asked.
        #[serde(default)]
        questions: Vec<super::question_state::Observation>,
    },
    /// Claude's PostCompact: a compaction ends the park the last Stop
    /// armed, so the hook arms it again. It ends no turn and proves
    /// nothing about the agent's questions, so it is stepped as the park
    /// it replaces.
    Compacted { stop: TurnEndReport, deadline: Ms },
    SessionStart {
        tool: Tool,
        session: SessionId,
        deadline: Ms,
    },
    /// The native Stop of a harness whose Stop hands off, answered at once
    /// and never parked. Whether its background wait is running is the
    /// monitor's own registration, not anything the hook saw.
    Handoff {
        /// A hook from before other harnesses handed off sends none: it
        /// was Grok's.
        #[serde(default = "grok")]
        tool: Tool,
        session: SessionId,
        /// Whether a Stop hook already continued this turn, as the harness
        /// says. The monitor distinguishes a wait-arm continuation from a
        /// legacy outage continuation.
        continued: bool,
        /// The harness's listing, read only for declarations.
        #[serde(default)]
        tasks: TaskSnapshot,
        /// When the hook started, by its own clock.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hook_started: Option<Ms>,
        deadline: Ms,
        /// Where the Stop sits in the agent's record, where the adapter can
        /// place it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        place: Option<TurnPlace>,
        /// The harness drops a continuation of this Stop.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        capped: bool,
    },
    /// Claude's SubagentStop or SubagentStart: evidence about what the
    /// agent declared, recorded and acknowledged at once. It is no Stop
    /// of the agent's, holds nothing for its session and is told nothing
    /// to pass on.
    Child {
        tool: Tool,
        seen: ChildReport,
        deadline: Ms,
    },
}

impl Report {
    pub(crate) fn tool(&self) -> Tool {
        match self {
            Report::TurnEnd { stop, .. } | Report::Compacted { stop, .. } => stop.tool,
            Report::SessionStart { tool, .. } | Report::Child { tool, .. } => *tool,
            Report::Handoff { tool, .. } => *tool,
        }
    }

    pub(crate) fn session(&self) -> &SessionId {
        match self {
            Report::TurnEnd { stop, .. } | Report::Compacted { stop, .. } => &stop.session,
            Report::SessionStart { session, .. } => session,
            Report::Handoff { session, .. } => session,
            Report::Child { seen, .. } => &seen.session,
        }
    }

    /// Unix ms past which the hook can no longer hold its wait, or `None`
    /// when it holds it for as long as its harness lets it run.
    pub(crate) fn deadline(&self) -> Option<Ms> {
        let at = match self {
            Report::TurnEnd { deadline, .. }
            | Report::Compacted { deadline, .. }
            | Report::SessionStart { deadline, .. }
            | Report::Handoff { deadline, .. }
            | Report::Child { deadline, .. } => *deadline,
        };
        (at != NO_DEADLINE).then_some(at)
    }

    /// A session start, a handoff or a child's report is answered once:
    /// none parks.
    pub(crate) fn parks(&self) -> bool {
        matches!(self, Report::TurnEnd { .. } | Report::Compacted { .. })
    }

    /// Whether its connection stands for its session's wait, taking the
    /// place of any older one. A handoff reports on that very wait, and a
    /// child's report is beside it: holding the session would end the
    /// park either one leaves alone.
    pub(crate) fn holds_session(&self) -> bool {
        !matches!(self, Report::Handoff { .. } | Report::Child { .. })
    }

    /// Whether its hook passes on what it is told to the agent. A child's
    /// hook does not, so nothing meant for the agent may be spent on it.
    pub(crate) fn reaches_agent(&self) -> bool {
        !matches!(self, Report::Child { .. })
    }
}

fn grok() -> Tool {
    Tool::Grok
}

/// What the hook is told to do, already reduced to what its wire can say.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "v", rename_all = "snake_case")]
pub(crate) enum WireVerdict {
    /// Not terminal for a Stop: the wait holds, and another verdict
    /// follows on the same connection.
    Park,
    Silent {
        why: SilentReason,
    },
    /// Wake with the rendered work. Answered with one [`TurnResult`].
    Deliver {
        presentation: PresentationId,
    },
    /// Wake with rendered text that is not work: nothing is presented.
    Notify,
    /// OpenCode's plugin renews its long-poll without a model turn.
    RenewWait,
    /// A child's report was taken: there is nothing to do or say.
    Recorded,
    Diagnostic {
        message: String,
    },
    /// A report that does not park got no verdict by the time it had to
    /// be answered: no decision was made, so each adapter frames its own
    /// timeout. Only ever framed by a hook or its child, never sent by a
    /// monitor.
    Unanswered {
        why: String,
    },
}

/// One verdict and the text it carries.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Frame {
    pub(crate) verdict: WireVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rendered: Option<String>,
}

impl Frame {
    pub(crate) fn bare(verdict: WireVerdict) -> Self {
        Frame {
            verdict,
            rendered: None,
        }
    }

    pub(crate) fn text(verdict: WireVerdict, rendered: String) -> Self {
        Frame {
            verdict,
            rendered: Some(rendered),
        }
    }

    /// Whether this frame ends a report's exchange.
    pub(crate) fn terminal(&self, parks: bool) -> bool {
        !parks || self.verdict != WireVerdict::Park
    }

    /// The presentation this frame hands over, which its result answers.
    pub(crate) fn presentation(&self) -> Option<&PresentationId> {
        match &self.verdict {
            WireVerdict::Deliver { presentation } => Some(presentation),
            _ => None,
        }
    }

    /// The Stop outcome this frame is: the hook's whole mapping, before
    /// the per-tool framing.
    pub(crate) fn outcome(&self) -> HookOutcome {
        let text = || self.rendered.clone().unwrap_or_default();
        match &self.verdict {
            WireVerdict::Park => HookOutcome::Diagnostic {
                message: "hook: the wait ended while still parked".into(),
            },
            WireVerdict::Silent { why } => HookOutcome::Silent { why: *why },
            WireVerdict::Deliver { .. } | WireVerdict::Notify => {
                HookOutcome::Continue { reason: text() }
            }
            WireVerdict::RenewWait => HookOutcome::RenewWait,
            WireVerdict::Recorded => HookOutcome::Diagnostic {
                message: "hook: a child's acknowledgement reached a Stop".into(),
            },
            WireVerdict::Diagnostic { .. } | WireVerdict::Unanswered { .. } => {
                HookOutcome::Diagnostic {
                    message: self.diagnostic().unwrap_or_default(),
                }
            }
        }
    }

    /// What an adapter that arms no wait of its own writes for this frame
    /// on its diagnostic channel, or `None` when it is no diagnostic.
    pub(crate) fn diagnostic(&self) -> Option<String> {
        match &self.verdict {
            WireVerdict::Diagnostic { message } => Some(message.clone()),
            WireVerdict::Unanswered { why } => Some(format!("hook: {why}")),
            _ => None,
        }
    }
}

/// A work item a presentation carries, with the identity its delivery
/// result names it by.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PresentedItem {
    pub(crate) identity: String,
    pub(crate) item: clank_core::wait::WaitItem,
}

/// An automatic wait's one answer to the presentation it was handed: what
/// of it it printed. A wait has no whole delivery to report: its harness
/// may cut its output, so only what it printed reached the agent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct WaitDelivery {
    pub(crate) presentation: PresentationId,
    pub(crate) portion: Portion,
}

/// How emitting a presentation went, from the hook connection that carried
/// it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum TurnResult {
    Delivered {
        presentation: PresentationId,
    },
    EmitFailed {
        presentation: PresentationId,
        why: String,
    },
}

impl TurnResult {
    pub(crate) fn presentation(&self) -> &PresentationId {
        match self {
            TurnResult::Delivered { presentation }
            | TurnResult::EmitFailed { presentation, .. } => presentation,
        }
    }
}

/// A local timeout is transport failure, not permission for a model turn.
/// A plugin that renews its poll can do so without involving the model.
pub(crate) fn expired_wait(tool: Tool) -> Frame {
    let renews = clank_core::harness::of(tool).behaviour.deadline
        == clank_core::harness::Deadline::RenewsPoll;
    Frame::bare(if renews {
        WireVerdict::RenewWait
    } else {
        WireVerdict::Diagnostic {
            message:
                "hook: the monitor did not answer before the deadline; pending work remains intact"
                    .into(),
        }
    })
}
