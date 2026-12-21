//! Shared test fixtures for the `status_tui` modules — snapshot/agent/PR
//! builders and the ANSI-stripping assertion helpers. Lives in its own
//! module (not the IO-shell `mod.rs`) so every sibling module's tests
//! import the same builders from one neutral place.

use crate::cli::status::StatusSnapshot;
use crate::lifecycle::{AgentLabel, CommitSha, PlanKey};
use clank_core::plan_view::WaitingOn;
use clank_core::repo_state::NonEmptyVec;
use clank_core::vocab::CommitGateState;
use clank_core::wait::PlanWorkState;

pub(crate) fn agent_row(
    label: &str,
    role: crate::cli::teams_config::RosterRole,
    auto: clank_core::vocab::AutoMode,
) -> crate::cli::status::AgentAutoRow {
    crate::cli::status::AgentAutoRow {
        label: label.to_string(),
        role,
        auto_mode: auto,
        auto_mode_explicit: None,
        tool: "claude".to_string(),
        invocation: "claude".to_string(),
        model: Default::default(),
        session: None,
        pending_fork: None,
        waiting_for_you: None,
        state: None,
        asking: None,
        repeated: None,

        attending: Vec::new(),
        unreadable: None,
        start: None,
        r#loop: Default::default(),
    }
}

/// A binding to `id` in `tool`'s store, as an agent config holds one.
pub(crate) fn bound(tool: clank_core::vocab::Tool, id: &str) -> clank_core::Session {
    clank_core::Session {
        id: clank_core::ids::SessionId::parse(id).unwrap(),
        tool,
        updated_at: "2026-09-22T00:00:00Z".to_string(),
        transcript: None,
    }
}

/// A current state holding evidence that its agent is working: the
/// record moved just now.
pub(crate) fn working_view() -> crate::cli::agent_state::View {
    use crate::cli::agent_state::{Activity, AgentState, Moving, Nudge, Observer, View};
    let now = crate::cli::recovery::unix_now();
    View::at(
        AgentState {
            monitor: Observer {
                pid: 1,
                birth: None,
            },
            activity: Activity::Working(Moving {
                moved: now,
                until: now + 3600,
            }),
            since: now,
            reachability: Default::default(),
            owed: None,
            nudge: Nudge::Nothing,
            cannot_resume: None,
            attending: Vec::new(),
            asking: None,
            repeated: None,
        },
        None,
        now,
    )
}

/// A master and a commit reviewer, each seen working: a row then draws
/// what its role owes, which is what most row tests are about.
pub(crate) fn two_agent_snap() -> StatusSnapshot {
    use crate::cli::teams_config::RosterRole;
    use clank_core::vocab::AutoMode;
    let mut s = snap(None, vec![]);
    s.agents = vec![
        agent_row("claude", RosterRole::Master, AutoMode::On),
        agent_row("codex", RosterRole::Commit, AutoMode::Off),
    ];
    for agent in &mut s.agents {
        agent.state = Some(working_view());
    }
    s
}

/// The candidate list the picker renders, with invocation + desc.
pub(crate) fn cand(
    label: &str,
    tool: &str,
    invocation: &str,
) -> crate::cli::status::AvailableAgent {
    crate::cli::status::AvailableAgent {
        label: label.to_string(),
        tool: tool.to_string(),
        invocation: invocation.to_string(),
        description: None,
    }
}

/// The single line containing `needle` (for SGR-on-the-right-line
/// assertions), or "" if none.
pub(crate) fn line_with<'a>(lines: &'a [String], needle: &str) -> &'a str {
    lines
        .iter()
        .find(|l| l.contains(needle))
        .map(String::as_str)
        .unwrap_or("")
}

pub(crate) const REVERSE: &str = "\x1b[7m"; // emit_selected band

pub(crate) fn plan_state(stem: &str, waiting_on: WaitingOn) -> PlanWorkState {
    PlanWorkState {
        handover: Default::default(),
        plan: PlanKey::parse(stem).unwrap(),
        sha: Some(CommitSha::parse(&format!("{:0<40}", "abc123")).unwrap()),
        gate: CommitGateState::Unreviewed,
        waiting_on,
        touched_code: false,
    }
}

/// A plan whose stages closed at the given times — the fixture for
/// every "how long has this agent owed it" assertion.
pub(crate) fn plan_state_at(
    stem: &str,
    waiting_on: WaitingOn,
    handover: clank_core::wait::Handover,
) -> PlanWorkState {
    PlanWorkState {
        handover,
        ..plan_state(stem, waiting_on)
    }
}

pub(crate) fn reviewer_missing(label: &str) -> WaitingOn {
    WaitingOn::ReviewerApprovalsMissing {
        missing: NonEmptyVec::new(vec![AgentLabel::parse(label).unwrap()]).unwrap(),
    }
}

pub(crate) fn snap(active_plan: Option<PlanWorkState>, queue: Vec<&str>) -> StatusSnapshot {
    StatusSnapshot {
        monitor: crate::cli::monitor::Liveness::None,
        forks: Vec::new(),
        repo_path: "/r".into(),
        basename: "r".into(),
        branch: Some("master".into()),
        head_sha: Some(format!("{:0<40}", "deadbeef")),
        head_subject: None,
        dirty: None,
        active_plan,
        last_finished: None,
        blocks: Vec::new(),
        queue: queue
            .into_iter()
            .map(|name| crate::cli::status::QueueItemView {
                priority: 500,
                name: name.to_string(),
                path: std::path::PathBuf::from(format!("/r/.clank/queue/500-{name}.md")),
            })
            .collect(),
        drafts: Vec::new(),
        sources: Vec::new(),
        sources_live: crate::cli::source_status::Live::Unavailable,
        master: Some("claude".into()),
        agents: Vec::new(),
        stash: Vec::new(),
        log_rows: Vec::new(),
        log_adopted_at: None,
        log_stands_for: Default::default(),
        log_next: None,
        github_events: Vec::new(),
        log_decorations: Default::default(),
        ad_hoc: Vec::new(),
        head_correction: None,
        warnings: Vec::new(),
        config_errors: Vec::new(),
    }
}

/// Roster rows for activity-projection tests: candidates come from
/// the roster (tui-adhoc-review-activity), so fixtures asserting
/// awaited/spinner state must declare who is on the team.
pub(crate) fn with_agents(
    mut s: StatusSnapshot,
    agents: &[(&str, crate::cli::teams_config::RosterRole)],
) -> StatusSnapshot {
    s.agents = agents
        .iter()
        .map(|(label, role)| crate::cli::status::AgentAutoRow {
            label: label.to_string(),
            role: *role,
            auto_mode: clank_core::vocab::AutoMode::On,
            auto_mode_explicit: None,
            tool: "claude".to_string(),
            invocation: "claude".to_string(),
            model: Default::default(),
            session: None,
            pending_fork: None,
            waiting_for_you: None,
            state: None,
            asking: None,
            repeated: None,

            attending: Vec::new(),
            unreadable: None,
            start: None,
            r#loop: Default::default(),
        })
        .collect();
    s
}

/// Visible text: ANSI escapes removed, trailing pad trimmed.
/// Tests pin what the EYE sees.
pub(crate) fn visible(line: &str) -> String {
    visible_untrimmed(line).trim_end().to_string()
}

/// `visible` without the trailing-pad trim — for asserting the
/// bar's exact padded width. Strips both CSI color sequences
/// (`ESC [ … m`) and OSC 8 hyperlinks (`ESC ] … ST`); the latter
/// matters because a URL like `github.com` contains an `m`, so
/// the CSI-only scan would stop mid-URL.
pub(crate) fn visible_untrimmed(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            // OSC: ESC ] … terminated by ST (ESC \) or BEL.
            Some(']') => {
                while let Some(e) = chars.next() {
                    if e == '\x07' {
                        break;
                    }
                    if e == '\x1b' {
                        chars.next(); // consume the ST's `\`
                        break;
                    }
                }
            }
            // CSI: ESC [ … terminated by a final byte (here `m`).
            _ => {
                for e in chars.by_ref() {
                    if e == 'm' {
                        break;
                    }
                }
            }
        }
    }
    out
}

/// A repo whose roster is claude(master) + codex(commit), matching
/// `two_agent_snap`, for the detail-action reuse tests.
pub(crate) fn detail_repo() -> tempfile::TempDir {
    let repo = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(repo.path().join(".clank")).unwrap();
    std::fs::write(
        repo.path().join(".clank/config.json"),
        r#"{"agents":{"claude":{"tool":"claude","role":"master"},"codex":{"tool":"codex","role":"commit"}}}"#,
    )
    .unwrap();
    repo
}

/// A user-scope library holding `labels` — `swap_repo_agent` copies
/// the incoming agent's DESCRIPTION from there, so a candidate that
/// is not in the library cannot be swapped in.
pub(crate) fn library_home(labels: &[&str]) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let agents: String = labels
        .iter()
        .map(|l| format!(r#""{l}":{{"tool":"codex"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    std::fs::create_dir_all(home.path().join(".clank")).unwrap();
    std::fs::write(
        home.path().join(".clank/config.json"),
        format!(r#"{{"agents":{{{agents}}},"teams":{{}}}}"#),
    )
    .unwrap();
    home
}

/// One copy of an event, addressed to `agent`.
pub(crate) fn event_copy(agent: &str, acked: bool) -> crate::cli::github::timeline::MemberRef {
    crate::cli::github::timeline::MemberRef {
        woken_at: Some(1),
        key: crate::cli::github::timeline::MemberKey {
            agent: agent.into(),
            source: "command-watch".into(),
            seq: 1,
            ident: String::new(),
        },
        acked,
        transport: crate::cli::github::log::Transport::Command,
        content: None,
    }
}

/// An event made of `members`, open while any is unacked.
pub(crate) fn merged_event(
    members: Vec<crate::cli::github::timeline::MemberRef>,
) -> crate::cli::github::timeline::MergedEvent {
    crate::cli::github::timeline::MergedEvent {
        replies: Vec::new(),
        reply_history_pruned: false,
        outgoing: Vec::new(),
        recurrence: None,
        at: 1,
        backend: crate::cli::github::timeline::Backend::Command,
        glyph: None,
        source: "watch".into(),
        kind: "k".into(),
        failure: false,
        detail: None,
        number: None,
        content: None,
        body: None,
        actor: None,
        url: None,
        seen_by: Vec::new(),
        sender: None,
        unhandled: members.iter().any(|m| !m.acked),
        baseline: false,
        members,
    }
}
