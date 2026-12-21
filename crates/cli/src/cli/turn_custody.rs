//! The monitor's custody of every agent's turn-ends.
//!
//! One [`SessionState`] per agent, keyed by its bound session, decides
//! what each Stop, attendance request, check-in and delivery result means
//! ([`clank_core::turn_policy`]). The monitor owns it alone: it persists
//! it as the bound session's [`Bound::Turn`] part of the agent's state,
//! renders every verdict's text, and commits a presentation's receipts
//! only on the `Delivered` its own connection carries. The hooks report
//! evidence and frame what they are told.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clank_core::turn_policy::{
    AttendReply, AttendRequest, Attending, CheckIn, Effect, Entry, Event, Facts, Handoff, Liveness,
    Ms, Output, OwedItem, Persisted, Phase, Presence, PresentationId, Qualifies, Quiet,
    ResultOutcome, SessionState, ShellProof, SilentWhy, TaskSnapshot, Unqualified, Unwatched,
    Verdict,
};
use clank_core::{AgentLabel, AutoMode, Role, SessionId, SilentReason, Tool};

use crate::agent_store::state::{self, Bound};

use super::turn_wire::{Frame, Report, TurnResult, WireVerdict};
use super::wake_render::WaitItem;

/// Unix milliseconds now.
pub(crate) fn now_ms() -> Ms {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as Ms)
        .unwrap_or(0)
}

/// What the monitor knows about one agent at the moment it evaluates an
/// event. Gathered afresh for every step; nothing here is cached.
pub(crate) struct Gathered {
    now: Ms,
    binding: Option<(Tool, SessionId)>,
    auto: Result<AutoMode, String>,
    role: Result<Role, String>,
    asking: Option<String>,
    blocked: bool,
    /// `None` before the monitor has folded the repo, or while one of the
    /// agent's logs is held by another process: what is owed is not known.
    /// Each item as the policy, a wake's text and a wait's frame take it.
    owed: Option<Vec<(OwedItem, WaitItem, clank_core::wait::WaitItem)>>,
    /// The monitor holds a live registration of this agent's session's
    /// background `clank wait`. Never true without a monitor.
    waiter: bool,
    outage_session: Option<SessionId>,
}

impl Gathered {
    /// The agent as it is now, owing `owed` (`None` when not yet known).
    pub(crate) fn of(
        repo: &Path,
        author: &AgentLabel,
        owed: Option<(&[clank_core::wait::WaitItem], Option<&Path>)>,
    ) -> Self {
        let dir = crate::agent_store::agents_root(repo).join(author.as_str());
        let stored = state::State::load(&dir).ok();
        let bound = stored.as_ref().and_then(|s| s.binding().ok().flatten());
        let binding = bound.as_ref().map(|s| (s.tool, s.id.clone()));
        let outage_session = stored
            .as_ref()
            .and_then(|s| {
                s.current::<clank_core::agent_config::OutageNotified>(Bound::Outage)
                    .ok()
                    .flatten()
            })
            .map(|(bound, _)| bound.id);
        let config = crate::agent_store::load_agent_config(repo, author);
        let home = match &binding {
            Some((tool, _)) => super::team::auto_mode_home(repo, author, *tool),
            None => std::env::var_os("HOME").map(PathBuf::from),
        };
        let auto = config
            .as_ref()
            .map_err(|e| format!("{e:#}"))
            .and_then(|cfg| {
                super::team::resolve_effective_auto_mode(cfg.as_ref(), home.as_deref())
                    .map_err(|e| format!("{e:#}"))
            });
        let role =
            crate::agent_store::resolve_role(repo, author).map_err(|e| role_failure(author, &e));
        let asking = binding
            .as_ref()
            .and_then(|(_, s)| super::question_state::asking(&dir, s.as_str()))
            .map(|q| q.header);
        Gathered {
            now: now_ms(),
            binding,
            auto,
            role,
            asking,
            blocked: super::wait::blocked(repo, author),
            owed: owed.map(|(items, cwd)| owed_items(items, cwd)),
            waiter: false,
            outage_session,
        }
    }

    /// Whether what the agent is owed is known.
    pub(crate) fn owed_known(&self) -> bool {
        self.owed.is_some()
    }

    /// The same agent, with the monitor's word on whether its session's
    /// background wait is registered.
    pub(crate) fn waiting(mut self, registered: bool) -> Self {
        self.waiter = registered;
        self
    }

    /// The native handoff Stop of `tool` for `session`, as the monitor
    /// would answer it with no custody of the agent's to step.
    pub(crate) fn handoff_verdict(
        &self,
        tool: Tool,
        session: &SessionId,
        continued: bool,
    ) -> Verdict {
        clank_core::turn_policy::handoff_verdict(
            &self.handoff(
                tool,
                session,
                continued,
                TaskSnapshot::Unavailable,
                None,
                None,
                false,
            ),
            false,
            &facts(self, Some(tool), &[], &Process),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn handoff(
        &self,
        tool: Tool,
        session: &SessionId,
        continued: bool,
        tasks: TaskSnapshot,
        hook_started: Option<Ms>,
        place: Option<clank_core::turn_policy::TurnPlace>,
        capped: bool,
    ) -> Handoff {
        Handoff {
            tool,
            session: session.clone(),
            wait_registered: self.waiter,
            continued: continued && self.outage_session.as_ref() != Some(session),
            tasks,
            hook_started,
            place,
            capped,
        }
    }

    /// The header of the question the agent is waiting on, if any.
    pub(crate) fn asking(&self) -> Option<&str> {
        self.asking.as_deref()
    }

    /// The same agent, judged as of `now`: a round that found a deadline
    /// passed at `now` steps it at that same moment.
    pub(crate) fn at(mut self, now: Ms) -> Self {
        self.now = now;
        self
    }

    fn owed_now(&self, custody: Option<&SessionState>) -> Vec<OwedItem> {
        match &self.owed {
            Some(owed) => owed.iter().map(|(o, _, _)| o.clone()).collect(),
            // Unknown is not "nothing": standing in the counted items
            // keeps an unfolded step from ending the repeat episode.
            None => custody
                .and_then(|s| s.repeat.as_ref())
                .map(|r| {
                    r.items
                        .iter()
                        .map(|identity| OwedItem {
                            identity: identity.clone(),
                            receipts: Vec::new(),
                            recurring: false,
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// The monitor's words for a role it cannot resolve: it arms nothing and
/// says so, because a guessed role arms a poll that can never return.
pub(crate) fn role_failure(author: &AgentLabel, e: &anyhow::Error) -> String {
    format!(
        "hook: cannot resolve `{}`'s role ({e:#}); arming no wait. Fix the roster and the next \
         turn-end will arm one.",
        author.as_str()
    )
}

/// Each owed item with the receipts a presentation of it would commit.
fn owed_items(
    items: &[clank_core::wait::WaitItem],
    source_cwd: Option<&Path>,
) -> Vec<(OwedItem, WaitItem, clank_core::wait::WaitItem)> {
    items
        .iter()
        .filter_map(|original| {
            let item =
                super::wake_render::mirror(std::slice::from_ref(original), source_cwd).pop()?;
            let mut receipts: Vec<String> =
                super::wake_render::selected_presentations(std::iter::once(&item))
                    .iter()
                    .map(|p| p.selector())
                    .collect();
            receipts.extend(
                super::wake_render::receipt_candidates(std::iter::once(&item))
                    .map(|c| c.selector.to_string()),
            );
            Some((
                OwedItem {
                    identity: item.identity(),
                    receipts,
                    recurring: matches!(original, clank_core::wait::WaitItem::Loop { .. }),
                },
                item,
                original.clone(),
            ))
        })
        .collect()
}

/// Whether a recorded process is still the one recorded, asked when a
/// transition evaluates it.
pub(crate) struct Process;

impl Liveness for Process {
    fn presence(&self, proof: &ShellProof) -> Presence {
        presence_of(proof, crate::proc_identity::inspect::inspect)
    }
}

/// What `inspect` says of `proof`'s process, by the kernel's own
/// distinctions: only an explicit end or another birth is gone. A token
/// this build cannot read, and any read that fails, claim nothing.
fn presence_of(
    proof: &ShellProof,
    inspect: impl FnOnce(
        i32,
        &crate::proc_identity::ProcToken,
    ) -> crate::proc_identity::inspect::Inspection,
) -> Presence {
    use crate::proc_identity::inspect::{Inspection, ProcessState};
    let Ok(token) = serde_json::from_str::<crate::proc_identity::ProcToken>(&proof.token) else {
        return Presence::Unknown;
    };
    match inspect(proof.pid, &token) {
        Inspection::Verified(details)
            if matches!(details.state, Ok(ProcessState::Zombie | ProcessState::Dead)) =>
        {
            Presence::Gone
        }
        Inspection::Verified(_) => Presence::Live,
        Inspection::Mismatched | Inspection::Ended => Presence::Gone,
        Inspection::Unavailable(_) => Presence::Unknown,
    }
}

/// A process's proof as the model carries it.
pub(crate) fn shell_proof(pid: i32, token: &crate::proc_identity::ProcToken) -> ShellProof {
    ShellProof {
        pid,
        token: serde_json::to_string(token).unwrap_or_default(),
    }
}

fn facts<'a>(
    g: &'a Gathered,
    tool: Option<Tool>,
    owed: &'a [OwedItem],
    live: &'a dyn Liveness,
) -> Facts<'a> {
    Facts {
        now: g.now,
        binding: g
            .binding
            .as_ref()
            .filter(|(bound, _)| tool.is_none_or(|t| t == *bound))
            .map(|(_, s)| s),
        auto: g.auto.clone(),
        role: g.role.clone(),
        asking: g.asking.is_some(),
        blocked: g.blocked,
        owed,
        owed_unknown: g.owed.is_none(),
        liveness: live,
        user_command: false,
    }
}

/// A presentation in flight, and what its `Delivered` commits.
pub(crate) struct Carried {
    conn: u64,
    via: Via,
    id: PresentationId,
    tool: Tool,
    session: SessionId,
    delivered: super::presentation::Carried,
    prepared: super::wake_receipt::Prepared,
    /// Taken before the presentation left, so its result is recorded and
    /// its receipts written even if a newer clank is installed meanwhile.
    settling: crate::upgrade::Permit,
}

/// What carried a presentation, and so which result may settle it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    /// A hook's report, answered with a [`TurnResult`].
    Hook,
    /// An automatic wait, answered with a
    /// [`WaitDelivery`](super::turn_wire::WaitDelivery).
    Wait,
}

/// A presentation handed to an automatic wait.
pub(crate) struct Handed {
    pub(crate) presentation: PresentationId,
    pub(crate) items: Vec<super::turn_wire::PresentedItem>,
    pub(crate) check_ins: Vec<clank_core::turn_policy::CheckInLine>,
}

/// What a `Delivered` commits: carried out by the monitor off its loop.
pub(crate) struct Commit {
    pub(crate) author: AgentLabel,
    carried: Carried,
}

impl Commit {
    /// The items the delivery discharged: a transient one, kept by the
    /// monitor until now, is owed no longer.
    pub(crate) fn presented(&self) -> &[String] {
        &self.carried.delivered.identities
    }

    /// Record the presentation, and run its receipt callbacks while the
    /// session that saw it still holds the label.
    pub(crate) async fn run(self, repo: &Path) {
        let Commit { author, carried } = self;
        let current = || {
            crate::agent_store::binding_matches(
                repo,
                &author,
                carried.tool,
                carried.session.as_str(),
            )
        };
        super::presentation::record_delivered(
            repo,
            &author,
            carried.tool,
            carried.session.as_str(),
            &carried.delivered,
            current,
            &carried.settling,
        );
        if !current() {
            return;
        }
        super::wake_receipt::dispatch(
            repo,
            &author,
            carried.prepared,
            carried.tool,
            current,
            &carried.settling,
        )
        .await;
    }
}

struct Custody {
    state: SessionState,
    carried: Option<Carried>,
    /// The newest of its deliverers' connections: its park.
    park: Option<u64>,
    stored: Option<Persisted>,
}

fn refused_as_stale(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| cause.is::<crate::upgrade::Stale>())
}

/// Every agent's turn-end state, as the monitor's loop drives it.
pub(crate) struct Turns {
    repo: PathBuf,
    agents: BTreeMap<AgentLabel, Custody>,
    /// Question evidence a held lock left unrecorded, by agent.
    questions: BTreeMap<AgentLabel, Vec<super::question_state::Observation>>,
    /// The agents whose park a verified user command is waiting on.
    user_commands: std::collections::BTreeSet<AgentLabel>,
    authority: crate::upgrade::Authority,
}

/// The turn record stored for whichever session holds the label, `None`
/// when there is none or it cannot be read: an unreadable record starts
/// the binding afresh.
pub(crate) fn load_stored(agent_dir: &Path) -> Option<Persisted> {
    let (bound, record) = state::State::load(agent_dir)
        .ok()?
        .current::<serde_json::Map<String, serde_json::Value>>(Bound::Turn)
        .ok()??;
    restored(record, &bound.id)
}

/// `record` as stored, naming no session: the binding is its session.
fn stored(record: &Persisted) -> anyhow::Result<serde_json::Value> {
    let mut value = serde_json::to_value(record)?;
    if let Some(fields) = value.as_object_mut() {
        fields.remove("binding");
    }
    Ok(value)
}

fn restored(
    mut record: serde_json::Map<String, serde_json::Value>,
    session: &SessionId,
) -> Option<Persisted> {
    record.insert("binding".into(), serde_json::to_value(session).ok()?);
    serde_json::from_value(serde_json::Value::Object(record)).ok()
}

/// Store `json`, a turn record as any build wrote it, as its session's.
#[cfg(test)]
pub(crate) fn place_stored(agent_dir: &Path, json: &str) {
    let record: Persisted = serde_json::from_str(json).unwrap();
    let permit = crate::upgrade::writing().unwrap();
    assert_eq!(
        write_stored(agent_dir, &record, &permit).unwrap(),
        Persist::Written
    );
}

/// The turn record as stored, if one is.
#[cfg(test)]
pub(crate) fn stored_record(agent_dir: &Path) -> Option<serde_json::Value> {
    state::State::load(agent_dir)
        .unwrap()
        .current::<serde_json::Value>(Bound::Turn)
        .unwrap()
        .map(|(_, record)| record)
}

/// What persisting a turn record came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Persist {
    Written,
    /// Its session no longer holds the label: nothing was written.
    Refused,
    /// Another process held the agent's lock: nothing was written, and
    /// the monitor's loop retries on its release (I9).
    Contended,
}

/// Write `record` as its session's turn record, only while that session
/// holds the label, without waiting for the agent's lock.
pub(crate) fn write_stored(
    agent_dir: &Path,
    record: &Persisted,
    permit: &crate::upgrade::Permit,
) -> anyhow::Result<Persist> {
    let value = stored(record)?;
    let written = state::try_transact(agent_dir, permit, |txn| {
        txn.patch(&record.binding, Bound::Turn, Some(&value))
    })?;
    Ok(match written {
        Some(true) => Persist::Written,
        Some(false) => Persist::Refused,
        None => Persist::Contended,
    })
}

impl Turns {
    pub(crate) fn new(repo: PathBuf) -> Self {
        Turns {
            repo,
            agents: BTreeMap::new(),
            questions: BTreeMap::new(),
            user_commands: Default::default(),
            authority: crate::upgrade::process().clone(),
        }
    }

    /// Answer to `authority` instead of this process's own.
    #[cfg(test)]
    pub(crate) fn guarded_by(mut self, authority: crate::upgrade::Authority) -> Self {
        self.authority = authority;
        self
    }

    fn agent_dir(&self, author: &AgentLabel) -> PathBuf {
        crate::agent_store::agents_root(&self.repo).join(author.as_str())
    }

    /// `author`'s state for its binding now: loaded from disk the first
    /// time, and started afresh when the binding has moved on.
    fn custody(&mut self, author: &AgentLabel, g: &Gathered) -> Option<&mut Custody> {
        let Some((_, bound)) = g.binding.as_ref() else {
            self.retire(author);
            return None;
        };
        if !self.agents.contains_key(author) {
            let stored = load_stored(&self.agent_dir(author));
            let state = match &stored {
                Some(p) if &p.binding == bound => SessionState::restored(p.clone()),
                _ => SessionState::new(bound.clone()),
            };
            self.agents.insert(
                author.clone(),
                Custody {
                    state,
                    carried: None,
                    park: None,
                    stored,
                },
            );
        }
        let custody = self.agents.get_mut(author)?;
        if &custody.state.binding != bound {
            custody.state.rebind(bound.clone());
            custody.carried = None;
            custody.park = None;
        }
        Some(custody)
    }

    /// `author` holds no binding: its attendance, the check-in that owes,
    /// its repeat count and any presentation in flight all described a
    /// session that is no longer its, so they end here. On disk they ended
    /// with the binding.
    pub(crate) fn retire(&mut self, author: &AgentLabel) {
        self.agents.remove(author);
        self.questions.remove(author);
    }

    /// Retire every agent held here that `bound` no longer names.
    pub(crate) fn retire_unbound(&mut self, bound: &std::collections::BTreeSet<AgentLabel>) {
        let gone: Vec<AgentLabel> = self
            .agents
            .keys()
            .filter(|author| !bound.contains(*author))
            .cloned()
            .collect();
        for author in gone {
            self.retire(&author);
        }
    }

    fn persist(&mut self, author: &AgentLabel, held: Option<&crate::upgrade::Permit>) {
        match self.try_persist(author, held) {
            Ok(Persist::Written) => {}
            Ok(Persist::Refused) => {
                tracing::debug!(%author, "turn state of a session that lost the label left unwritten")
            }
            Ok(Persist::Contended) => {
                tracing::debug!(%author, "turn state left for the agent's lock's release")
            }
            Err(e) if refused_as_stale(&e) => {
                tracing::debug!(%author, %e, "turn state left unwritten")
            }
            Err(e) => eprintln!("monitor: could not record `{author}`'s turn state: {e:#}"),
        }
    }

    /// Write `author`'s state if it changed, under `held`, else under its
    /// presentation in flight's permit, else under a new one. Never waits
    /// for the agent's lock: a record left unwritten is written again by
    /// [`Self::retry_unwritten`].
    fn try_persist(
        &mut self,
        author: &AgentLabel,
        held: Option<&crate::upgrade::Permit>,
    ) -> anyhow::Result<Persist> {
        let dir = self.agent_dir(author);
        let authority = &self.authority;
        let Some(custody) = self.agents.get_mut(author) else {
            return Ok(Persist::Written);
        };
        let now = custody.state.persisted();
        if custody.stored.as_ref() == Some(&now) {
            return Ok(Persist::Written);
        }
        let fresh;
        let permit = match held.or(custody.carried.as_ref().map(|c| &c.settling)) {
            Some(permit) => permit,
            None => {
                fresh = authority.permit()?;
                &fresh
            }
        };
        let persisted = write_stored(&dir, &now, permit)?;
        if persisted == Persist::Written {
            custody.stored = Some(now);
        }
        Ok(persisted)
    }

    /// Write every turn record and question evidence a held lock left
    /// unwritten. The loop calls this when a lock it found held is
    /// released.
    pub(crate) fn retry_unwritten(&mut self) {
        let authors: Vec<AgentLabel> = self
            .agents
            .iter()
            .filter(|(_, c)| c.stored.as_ref() != Some(&c.state.persisted()))
            .map(|(author, _)| author.clone())
            .collect();
        for author in authors {
            self.persist(&author, None);
        }
        for (author, observations) in std::mem::take(&mut self.questions) {
            self.record_questions(&author, observations);
        }
    }

    fn step(
        &mut self,
        author: &AgentLabel,
        g: &Gathered,
        tool: Option<Tool>,
        event: Event,
    ) -> Option<Output> {
        let out = self.step_in_memory(author, g, tool, event);
        self.persist(author, None);
        out
    }

    fn step_under(
        &mut self,
        author: &AgentLabel,
        g: &Gathered,
        tool: Option<Tool>,
        event: Event,
        permit: &crate::upgrade::Permit,
    ) -> Option<Output> {
        let out = self.step_in_memory(author, g, tool, event);
        self.persist(author, Some(permit));
        out
    }

    fn step_in_memory(
        &mut self,
        author: &AgentLabel,
        g: &Gathered,
        tool: Option<Tool>,
        event: Event,
    ) -> Option<Output> {
        let releasing = self.user_commands.contains(author);
        let custody = self.custody(author, g)?;
        if let Some(owed) = &g.owed {
            let messages = super::attend_child::messages(owed.iter().map(|(_, _, item)| item));
            custody.state.replied(&messages);
        }
        let owed = g.owed_now(Some(&custody.state));
        Some(custody.state.step(
            event,
            &Facts {
                user_command: releasing,
                ..facts(g, tool, &owed, &Process)
            },
        ))
    }

    /// Apply a subagent's report to what `author` attends, and say whether
    /// it was its bound session's. Needs no fold: it presents nothing.
    fn child(
        &mut self,
        author: &AgentLabel,
        g: &Gathered,
        tool: Tool,
        seen: &clank_core::turn_policy::ChildReport,
        permit: &crate::upgrade::Permit,
    ) -> bool {
        let Some(custody) = self.custody(author, g) else {
            return false;
        };
        let recorded = custody
            .state
            .child(seen, &facts(g, Some(tool), &[], &Process));
        self.persist(author, Some(permit));
        recorded
    }

    /// Every child repository a bound agent held here attends, as its
    /// watcher takes it.
    pub(crate) fn children(&self) -> Vec<super::attend_child::Watched> {
        self.agents
            .iter()
            .flat_map(|(author, c)| watched(author, &c.state))
            .collect()
    }

    /// `author`'s attendance watched by `watch` in `session`, while it is
    /// still that: the session holds the label and the attendance still
    /// stands, waiting for what it waited for when `watch` was given.
    pub(crate) fn child_watch(
        &mut self,
        author: &AgentLabel,
        g: &Gathered,
        session: &SessionId,
        watch: clank_core::turn_policy::WatchId,
    ) -> Option<super::attend_child::Watched> {
        let custody = self.custody(author, g)?;
        if &custody.state.binding != session {
            return None;
        }
        watched(author, &custody.state)
            .into_iter()
            .find(|w| w.watch == watch)
    }

    /// Record that the agent was told what `watch` saw in `session`: the
    /// stall episodes told (`told`), and whether its end. Nothing is
    /// recorded for an attendance no longer watched by it. Whether the
    /// entry changed.
    pub(crate) fn child_saw(
        &mut self,
        author: &AgentLabel,
        g: &Gathered,
        session: &SessionId,
        watch: clank_core::turn_policy::WatchId,
        told: Vec<String>,
        ended: bool,
    ) -> bool {
        if self.child_watch(author, g, session, watch).is_none() {
            return false;
        }
        let Some(custody) = self.custody(author, g) else {
            return false;
        };
        let changed = match ended {
            true => custody.state.child_ended(watch),
            false => custody.state.child_told(watch, told),
        };
        self.persist(author, None);
        changed
    }

    /// The agents whose next Stop, or parked report, ends rather than parks
    /// because a verified user command waits for them. Replaces the last set.
    pub(crate) fn set_user_commands(&mut self, waiting: std::collections::BTreeSet<AgentLabel>) {
        self.user_commands = waiting;
    }

    /// Whether `author`'s custody holds a presentation in flight.
    pub(crate) fn presenting(&self, author: &AgentLabel) -> bool {
        self.agents
            .get(author)
            .is_some_and(|c| c.state.outstanding.is_some())
    }

    /// Apply what a Stop proves about the agent's questions, before its
    /// facts are gathered: the question it ended is over. Evidence a held
    /// lock leaves unrecorded is kept for [`Self::retry_unwritten`].
    pub(crate) fn observe_questions(&mut self, author: &AgentLabel, report: &Report) {
        if let Report::TurnEnd { questions, .. } = report
            && !questions.is_empty()
        {
            self.record_questions(author, questions.clone());
        }
    }

    /// Record question evidence, keeping what a held lock leaves
    /// unrecorded for [`Self::retry_unwritten`].
    pub(crate) fn record_questions(
        &mut self,
        author: &AgentLabel,
        observations: Vec<super::question_state::Observation>,
    ) {
        match super::question_state::try_observe(&self.agent_dir(author), observations.clone()) {
            Ok(true) => {}
            Ok(false) => self
                .questions
                .entry(author.clone())
                .or_default()
                .extend(observations),
            Err(e) => tracing::debug!(%author, %e, "question evidence was not recorded"),
        }
    }

    /// Answer `report`, carried by connection `conn`. `first` is the
    /// report's first step; a parked one is stepped again later. `None`
    /// when what is owed is not known yet: the report waits for a fold.
    pub(crate) fn answer(
        &mut self,
        author: &AgentLabel,
        conn: u64,
        report: &Report,
        first: bool,
        g: &Gathered,
    ) -> Option<Frame> {
        // Before anything is stepped: a stale monitor answers nothing, so
        // the report is still whole for the monitor that follows it.
        let permit = self.authority.permit().ok()?;
        let event = match report {
            Report::Handoff {
                tool,
                session,
                continued,
                tasks,
                hook_started,
                place,
                capped,
                ..
            } => {
                let event = Event::NativeTurnEnd(g.handoff(
                    *tool,
                    session,
                    *continued,
                    tasks.clone(),
                    *hook_started,
                    place.clone(),
                    *capped,
                ));
                let stepped = first
                    .then(|| self.step_under(author, g, Some(*tool), event, &permit))
                    .flatten();
                let verdict = match stepped {
                    Some(Output::Verdict(verdict)) => verdict,
                    _ => g.handoff_verdict(*tool, session, *continued),
                };
                return Some(self.frame(author, conn, report, verdict, permit, g));
            }
            Report::Child { tool, seen, .. } => {
                let recorded = first && self.child(author, g, *tool, seen, &permit);
                return Some(Frame::bare(match recorded {
                    true => WireVerdict::Recorded,
                    false => WireVerdict::Silent {
                        why: SilentReason::StaleBinding,
                    },
                }));
            }
            _ if g.owed.is_none() => return None,
            Report::TurnEnd { stop, .. } if first => Event::TurnEnd(stop.clone()),
            Report::TurnEnd { stop, .. } => Event::Parked(stop.clone()),
            Report::Compacted { stop, .. } => Event::Compacted(stop.clone()),
            Report::SessionStart { session, .. } => Event::SessionStart(session.clone()),
        };
        let tool = report.tool();
        let Some(Output::Verdict(verdict)) = self.step_under(author, g, Some(tool), event, &permit)
        else {
            return Some(Frame::bare(WireVerdict::Silent {
                why: SilentReason::StaleBinding,
            }));
        };
        Some(self.frame(author, conn, report, verdict, permit, g))
    }

    /// `verdict` as `report`'s carrier on `conn` is told it. A presentation
    /// is held as carried by `conn` under `permit` until its result.
    fn frame(
        &mut self,
        author: &AgentLabel,
        conn: u64,
        report: &Report,
        verdict: Verdict,
        permit: crate::upgrade::Permit,
        g: &Gathered,
    ) -> Frame {
        let tool = report.tool();
        match verdict {
            Verdict::Deliver {
                presentation,
                identities,
                repeat,
                escalated,
                notices,
            } => {
                let items: Vec<&WaitItem> = g
                    .owed
                    .iter()
                    .flatten()
                    .filter(|(owed, _, _)| identities.contains(&owed.identity))
                    .map(|(_, item, _)| item)
                    .collect();
                let role = g.role.clone().unwrap_or(Role::Reviewer);
                let mut text = if items.is_empty() {
                    String::new()
                } else {
                    super::wake_render::render_wait_items_ref(&items, author, role)
                };
                if escalated {
                    let duties: Vec<String> = items
                        .iter()
                        .filter_map(|item| super::wake_render::duty_line(item, role))
                        .collect();
                    if let Some(more) = super::wake_repeat::escalation(repeat, &duties) {
                        text.push_str(&more);
                    }
                }
                for notice in &notices {
                    text.push_str("\n\n");
                    text.push_str(&super::wake_render::notice_text(notice, tool));
                }
                let text = text.trim_start().to_string();
                // A session start's context earns receipts only where it
                // reaches the model.
                let commits = !matches!(report, Report::SessionStart { .. })
                    || clank_core::harness::of(tool)
                        .behaviour
                        .session_start_reaches_model;
                let (delivered, prepared) = if commits {
                    (
                        super::wake_render::carried(items.iter().copied()),
                        super::wake_receipt::prepare(
                            &self.repo,
                            author,
                            super::wake_render::receipt_candidates(items.iter().copied()),
                        ),
                    )
                } else {
                    Default::default()
                };
                if let Some(custody) = self.agents.get_mut(author) {
                    custody.carried = Some(Carried {
                        conn,
                        via: Via::Hook,
                        id: presentation.clone(),
                        tool,
                        session: report.session().clone(),
                        delivered,
                        prepared,
                        settling: permit,
                    });
                }
                Frame::text(WireVerdict::Deliver { presentation }, text)
            }
            other => frame_of(other, tool),
        }
    }

    /// What `tool` session `session`'s automatic wait on connection `conn`
    /// is handed, if anything: the turn policy's answer to that park, held
    /// as carried by `conn` until its result. `None` while what is owed is
    /// not known.
    pub(crate) fn serve_wait(
        &mut self,
        author: &AgentLabel,
        conn: u64,
        tool: Tool,
        session: &SessionId,
        g: &Gathered,
    ) -> Option<Handed> {
        let owed = g.owed.as_ref()?;
        let permit = self.authority.permit().ok()?;
        let Some(Output::Verdict(Verdict::Deliver {
            presentation,
            identities,
            notices,
            ..
        })) = self.step_under(
            author,
            g,
            Some(tool),
            Event::Waiting(session.clone()),
            &permit,
        )
        else {
            return None;
        };
        let items = owed
            .iter()
            .filter(|(owed, _, _)| identities.contains(&owed.identity))
            .map(|(owed, _, item)| super::turn_wire::PresentedItem {
                identity: owed.identity.clone(),
                item: item.clone(),
            })
            .collect();
        // A wait's verdict carries no notice but its check-in: declaration
        // feedback stays with the Stop.
        let check_ins = notices
            .into_iter()
            .flat_map(|n| match n {
                clank_core::turn_policy::Notice::CheckIn(lines) => lines,
                _ => Vec::new(),
            })
            .collect();
        if let Some(custody) = self.agents.get_mut(author) {
            // The wait records its own delivery before it answers, so its
            // result commits nothing more here.
            custody.carried = Some(Carried {
                conn,
                via: Via::Wait,
                id: presentation.clone(),
                tool,
                session: session.clone(),
                delivered: Default::default(),
                prepared: Default::default(),
                settling: permit,
            });
        }
        Some(Handed {
            presentation,
            items,
            check_ins,
        })
    }

    /// The terminal verdict a parked report gets at its hook's deadline.
    pub(crate) fn deadline_frame(tool: Tool) -> Frame {
        match clank_core::harness::of(tool).deadline_verdict() {
            clank_core::turn_policy::DeadlineVerdict::ReArm => Frame::text(
                WireVerdict::Notify,
                super::wake_render::REARM_REASON.to_string(),
            ),
            clank_core::turn_policy::DeadlineVerdict::RenewWait => {
                Frame::bare(WireVerdict::RenewWait)
            }
            clank_core::turn_policy::DeadlineVerdict::Failed(message) => {
                Frame::bare(WireVerdict::Diagnostic { message })
            }
        }
    }

    /// The agent whose in-flight presentation connection `conn` carries.
    pub(crate) fn carrier(&self, conn: u64) -> Option<&AgentLabel> {
        self.agents
            .iter()
            .find(|(_, c)| c.carried.as_ref().is_some_and(|c| c.conn == conn))
            .map(|(author, _)| author)
    }

    /// A result from connection `conn`. Only the connection that carried a
    /// presentation can answer for it: a result from any other is refused
    /// and commits nothing.
    pub(crate) fn result(
        &mut self,
        author: &AgentLabel,
        conn: u64,
        result: TurnResult,
        g: &Gathered,
    ) -> Result<Option<Commit>, String> {
        self.carried_by(author, conn, Via::Hook, result.presentation())?;
        let event = match &result {
            TurnResult::Delivered { presentation } => Event::Delivered(presentation.clone()),
            TurnResult::EmitFailed { presentation, .. } => Event::EmitFailed(presentation.clone()),
        };
        self.settle(author, g, event)
    }

    /// An automatic wait's answer from connection `conn`: only the wait
    /// that carried the presentation can answer for it, and only with what
    /// it printed.
    pub(crate) fn printed(
        &mut self,
        author: &AgentLabel,
        conn: u64,
        delivery: super::turn_wire::WaitDelivery,
        g: &Gathered,
    ) -> Result<(), String> {
        self.carried_by(author, conn, Via::Wait, &delivery.presentation)?;
        self.settle(
            author,
            g,
            Event::DeliveredPortion(delivery.presentation, delivery.portion),
        )
        .map(drop)
    }

    /// Whether `author`'s presentation `id` is in flight on connection
    /// `conn`, carried `via` it: a result from anything else commits nothing.
    fn carried_by(
        &self,
        author: &AgentLabel,
        conn: u64,
        via: Via,
        id: &PresentationId,
    ) -> Result<(), String> {
        let carries = self
            .agents
            .get(author)
            .and_then(|c| c.carried.as_ref())
            .is_some_and(|c| c.conn == conn && c.via == via && &c.id == id);
        match carries {
            true => Ok(()),
            false => Err(format!(
                "a result for {id:?} came from a connection that did not carry it as a \
                 {via:?} carrier"
            )),
        }
    }

    /// Connection `conn` closed. A presentation it carried and never
    /// answered for failed, terminally.
    pub(crate) fn closed(&mut self, author: &AgentLabel, conn: u64, g: &Gathered) {
        let Some(id) = self
            .agents
            .get(author)
            .and_then(|c| c.carried.as_ref())
            .filter(|c| c.conn == conn)
            .map(|c| c.id.clone())
        else {
            return;
        };
        let _ = self.settle(author, g, Event::EmitFailed(id));
    }

    /// Connection `conn` is one of `author`'s deliverers. The newest is its
    /// park, and a new park means it is watched again.
    pub(crate) fn watch(&mut self, author: &AgentLabel, conn: u64, g: impl FnOnce() -> Gathered) {
        if self
            .agents
            .get(author)
            .is_some_and(|c| c.park.is_some_and(|p| p >= conn))
        {
            return;
        }
        let Some(custody) = self.custody(author, &g()) else {
            return;
        };
        if custody.park.is_some_and(|p| p >= conn) {
            return;
        }
        custody.park = Some(conn);
        custody.state.watched();
        self.persist(author, None);
    }

    /// Deliverer `conn` ended unanswered. If it was `author`'s park, the
    /// agent has had no waiter since now. Whether its turn is over is the
    /// Stop that park reported to say, never the park's ending.
    pub(crate) fn lost(&mut self, author: &AgentLabel, conn: u64, g: &Gathered) {
        let Some(custody) = self.custody(author, g) else {
            return;
        };
        if custody.park != Some(conn) {
            return;
        }
        custody.state.unwatched = Some(Unwatched { since: g.now });
        self.persist(author, None);
    }

    /// `author`'s hook was told to wake it at its deadline, outside any
    /// step: it is past the Stop that hook reported.
    pub(crate) fn woken(&mut self, author: &AgentLabel) {
        let Some(custody) = self
            .agents
            .get_mut(author)
            .filter(|c| c.state.stopped.is_some())
        else {
            return;
        };
        custody.state.stopped = None;
        self.persist(author, None);
    }

    fn settle(
        &mut self,
        author: &AgentLabel,
        g: &Gathered,
        event: Event,
    ) -> Result<Option<Commit>, String> {
        // Stepped and written while the presentation still holds its
        // permit: taking it first would leave the result unwritten by a
        // monitor that has since seen a newer clank installed.
        let out = self.step(author, g, None, event);
        let carried = self.agents.get_mut(author).and_then(|c| c.carried.take());
        match out {
            Some(Output::Result(ResultOutcome::Resolved(effects))) => Ok(effects
                .iter()
                .any(|e| matches!(e, Effect::CommitReceipts(_)))
                .then_some(carried)
                .flatten()
                .map(|carried| Commit {
                    author: author.clone(),
                    carried,
                })),
            Some(Output::Result(ResultOutcome::Duplicate)) => Ok(None),
            Some(Output::Result(ResultOutcome::ProtocolViolation(id))) => {
                Err(format!("a result for {id:?}, which is not in flight"))
            }
            _ => Err("the result's session is no longer bound".into()),
        }
    }

    /// An attendance request, from `clank attend` or `clank run`, or why
    /// it was not carried out.
    pub(crate) fn attend(
        &mut self,
        author: &AgentLabel,
        request: AttendRequest,
        g: &Gathered,
    ) -> Result<String, String> {
        let listed = g.binding.as_ref().is_some_and(|(tool, _)| {
            clank_core::harness::of(*tool)
                .behaviour
                .lists_background_tasks
        });
        let said = match &request {
            AttendRequest::Run { desc, expect, .. } => Some((
                format!("the `clank run` \"{desc}\""),
                "until its process ends, which wakes you once".to_string(),
                *expect,
            )),
            AttendRequest::Declare { name, expect, .. } => Some((
                format!("\"{name}\""),
                match listed {
                    true => "until your harness stops listing the task with that exact \
                             description and any background work it left running"
                        .to_string(),
                    false => "until you clear it with `clank attend --clear` once your harness \
                              reports it finished"
                        .to_string(),
                },
                *expect,
            )),
            AttendRequest::Child { target, expect, .. } => {
                Some((target.repo.clone(), child_ends(target.until), *expect))
            }
            AttendRequest::Clear { .. } => None,
        };
        let attending = |verb: &str| {
            let (what, ends, expect) = said.clone().expect("an attend names what it attends");
            format!(
                "{verb} {what} {ends}. Work you have already been shown stays quiet and new work \
                 still wakes you; if it is still going after {} you are checked in on once, \
                 through your wait when your turn has ended. Anything else you attend is \
                 unchanged.",
                super::attend::duration_arg(expect / 1000),
            )
        };
        let before = self.custody(author, g).map(|c| c.state.clone());
        let out = self.step_in_memory(author, g, None, Event::Attend(request));
        // A run acknowledged here execs at once, and only the turn record
        // brings its registration back after a restart: an unwritten one is
        // not accepted, and is undone so memory never claims more than disk.
        let unwritten = match self.try_persist(author, None) {
            Ok(Persist::Written) => None,
            Ok(Persist::Refused) => Some("this session no longer holds the label".to_string()),
            Ok(Persist::Contended) => Some(
                "another clank process holds the agent's state; try again in a moment".to_string(),
            ),
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(why) = unwritten {
            if let (Some(custody), Some(before)) = (self.agents.get_mut(author), before) {
                custody.state = before;
            }
            return Err(format!(
                "could not record this in `{author}`'s turn state ({why}), so nothing was recorded"
            ));
        }
        match out {
            Some(Output::Attend(AttendReply::Accepted)) => Ok(attending("attending")),
            Some(Output::Attend(AttendReply::Renewed)) => Ok(attending("renewed: attending")),
            Some(Output::Attend(AttendReply::Cleared { removed: 0 })) => {
                Ok("that was not attended; nothing changed".into())
            }
            Some(Output::Attend(AttendReply::Cleared { removed })) => Ok(format!(
                "no longer attending {removed} {}; any check-in {} owed is cancelled",
                if removed == 1 { "thing" } else { "things" },
                if removed == 1 { "it" } else { "they" },
            )),
            _ => Err("this session no longer holds the label, so nothing was recorded".into()),
        }
    }

    /// Retire every run of `author`'s whose registered process is gone.
    /// Whether any was: what they held quiet is deliverable now.
    pub(crate) fn end_gone_runs(&mut self, author: &AgentLabel, g: &Gathered) -> bool {
        let Some(custody) = self.custody(author, g) else {
            return false;
        };
        let Some(tool) = g.binding.as_ref().map(|(tool, _)| *tool) else {
            return false;
        };
        let ended = custody.state.end_gone_runs(&Process, tool);
        if ended {
            self.persist(author, None);
        }
        ended
    }

    /// Every run registered with an agent in custody, by its proof: the
    /// processes whose exits [`Self::end_gone_runs`] retires.
    pub(crate) fn runs(&self) -> Vec<(AgentLabel, clank_core::turn_policy::ShellProof)> {
        self.agents
            .iter()
            .flat_map(|(author, c)| {
                c.state
                    .attendances
                    .iter()
                    .filter_map(|e| e.proof().map(|p| (author.clone(), p.clone())))
            })
            .collect()
    }

    /// The soonest moment a check-in is due or a presentation in flight
    /// runs out of time, across every agent.
    pub(crate) fn next_deadline(&self) -> Option<Ms> {
        self.agents
            .values()
            .flat_map(|c| [c.state.next_deadline(), c.state.delivery_deadline()])
            .flatten()
            .min()
    }

    /// The agents whose presentation in flight has had its time by `now`.
    pub(crate) fn overdue_authors(&self, now: Ms) -> Vec<AgentLabel> {
        self.agents
            .iter()
            .filter(|(_, c)| c.state.delivery_deadline().is_some_and(|at| at <= now))
            .map(|(author, _)| author.clone())
            .collect()
    }

    /// Fail `author`'s presentation in flight if its carrier has had
    /// [`clank_core::turn_policy::DELIVERY_RESULT_WITHIN`] and not answered.
    /// Whether one was failed: what it carried stays owed and undelivered,
    /// and a result its carrier sends later is refused, as any result for
    /// nothing in flight is.
    pub(crate) fn expire(&mut self, author: &AgentLabel, g: &Gathered) -> bool {
        let expired = matches!(
            self.step(author, g, None, Event::ResultOverdue),
            Some(Output::Result(ResultOutcome::Resolved(_)))
        );
        if expired && let Some(custody) = self.agents.get_mut(author) {
            custody.carried = None;
        }
        expired
    }

    /// What `author`'s presentation in flight carries, and when it stops
    /// counting as a delivery (unix seconds).
    pub(crate) fn in_flight(&self, author: &AgentLabel) -> Option<(Vec<String>, u64)> {
        let p = self.agents.get(author)?.state.outstanding.as_ref()?;
        Some((p.identities.clone(), p.expires().div_ceil(1000)))
    }

    /// The agents with a check-in due by `now`.
    pub(crate) fn due_authors(&self, now: Ms) -> Vec<AgentLabel> {
        self.agents
            .iter()
            .filter(|(_, c)| c.state.next_deadline().is_some_and(|at| at <= now))
            .map(|(author, _)| author.clone())
            .collect()
    }

    /// Step `author` at a check-in's deadline: every entry it passed is
    /// owed its check-in from now, which the agent's next park presents.
    pub(crate) fn fall_due(&mut self, author: &AgentLabel, g: &Gathered) {
        self.step(author, g, None, Event::CheckInDue);
    }

    /// The facts changed: an owed-work change ends the repeat episode.
    pub(crate) fn observed(&mut self, author: &AgentLabel, g: &Gathered) {
        if g.owed.is_some() {
            self.step(author, g, None, Event::Observed);
        }
    }

    /// Whether `author` has a repeat count an owed-work change could end.
    pub(crate) fn counting(&self, author: &AgentLabel) -> bool {
        self.agents
            .get(author)
            .is_some_and(|c| c.state.repeat.is_some())
            || load_stored(&self.agent_dir(author)).is_some_and(|p| p.repeat.is_some())
    }

    /// Whether recovery must leave `author` alone: the model's own answer.
    pub(crate) fn recovery_quiet(&mut self, author: &AgentLabel, g: &Gathered) -> Option<Quiet> {
        let custody = self.custody(author, g)?;
        let owed = g.owed_now(Some(&custody.state));
        custody
            .state
            .recovery_quiet(&facts(g, None, &owed, &Process))
    }

    /// What recovery, status and the TUI take of `author`: its attendance,
    /// its question, once it escalates its repeat count, a lost park, and
    /// the Stop it last reported.
    pub(crate) fn projection(
        &mut self,
        author: &AgentLabel,
        g: &Gathered,
    ) -> super::recovery::Projection {
        let asking = g.asking().map(str::to_string);
        let Some(custody) = self.custody(author, g) else {
            return super::recovery::Projection {
                asking,
                ..Default::default()
            };
        };
        let owed = g.owed_now(Some(&custody.state));
        let attended = custody
            .state
            .standing(&facts(g, None, &owed, &Process))
            .into_iter()
            .map(|(entry, qualifies)| attended(entry, &qualifies))
            .collect();
        super::recovery::Projection {
            attended,
            asking,
            repeated: custody
                .state
                .repeat
                .as_ref()
                .map(|r| r.count)
                .filter(|n| *n >= clank_core::turn_policy::ESCALATE_AT),
            unwatched: custody.state.unwatched,
            stopped: custody.state.stopped.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn state(&self, author: &AgentLabel) -> Option<&SessionState> {
        self.agents.get(author).map(|c| &c.state)
    }
}

/// The frame a verdict that presents nothing is: its wire form and the
/// text it wakes with, if any.
pub(crate) fn frame_of(verdict: Verdict, tool: Tool) -> Frame {
    match verdict {
        Verdict::Silent(why) => Frame::bare(WireVerdict::Silent {
            why: match why {
                SilentWhy::StaleBinding => SilentReason::StaleBinding,
                SilentWhy::AutoOff => SilentReason::AutoOff,
                SilentWhy::WaitArmed => SilentReason::WaitArmed,
                SilentWhy::WaitNeverRegistered => SilentReason::WaitNeverRegistered,
                SilentWhy::UserCommand => SilentReason::UserCommand,
                SilentWhy::ContinuationCapped => SilentReason::ContinuationCapped,
            },
        }),
        Verdict::Park => Frame::bare(WireVerdict::Park),
        Verdict::Notify(notices) => Frame::text(
            WireVerdict::Notify,
            notices
                .iter()
                .map(|notice| super::wake_render::notice_text(notice, tool))
                .collect::<Vec<_>>()
                .join("\n\n"),
        ),
        Verdict::Failed(message) => Frame::bare(WireVerdict::Diagnostic { message }),
        Verdict::Deliver { .. } => Frame::bare(WireVerdict::Diagnostic {
            message: "hook: a presentation reached a path that cannot carry one".into(),
        }),
    }
}

fn rfc3339(ms: Ms) -> String {
    time::OffsetDateTime::from_unix_timestamp_nanos(ms as i128 * 1_000_000)
        .ok()
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_default()
}

/// Each child `author`'s session in `state` attends, as its watcher takes it.
fn watched(author: &AgentLabel, state: &SessionState) -> Vec<super::attend_child::Watched> {
    state
        .children()
        .into_iter()
        .map(|(watch, name, target, told)| super::attend_child::Watched {
            author: author.clone(),
            session: state.binding.clone(),
            watch,
            name: name.to_string(),
            target: target.clone(),
            told: told.to_vec(),
        })
        .collect()
}

/// What ends an attendance on a child, as its acceptance says it.
fn child_ends(until: clank_core::turn_policy::Until) -> String {
    use clank_core::turn_policy::Until;
    let event = match until {
        Until::Commit => "its HEAD moves",
        Until::Reply => "one of its agents messages you",
        Until::Finished => "a plan finishes there",
    };
    format!(
        "until {event}, which wakes you with a message (a reply is its own); you are also told, \
         once each, of an agent of its past its deadline or unreachable, its monitor not \
         running, or a block it raises, and that it ended if it can no longer be watched"
    )
}

/// How a published attendance whose check-in is owed says so.
pub(crate) const CHECK_IN_DUE: &str = "check-in due";

/// One entry as status and the TUI show it, with why it covers nothing
/// when it does not.
fn attended(entry: &Entry, qualifies: &Qualifies) -> super::agent_state::Attended {
    let shell = entry.proof();
    super::agent_state::Attended {
        task: entry.name().to_string(),
        expect: Some(super::agent_state::Expectation {
            since: rfc3339(entry.window.since),
            secs: entry.window.expect / 1000,
        }),
        desc: Some(entry.desc.clone()),
        pid: shell.map(|p| p.pid),
        token: shell.and_then(|p| serde_json::from_str(&p.token).ok()),
        at: rfc3339(entry.window.since),
        declared: !matches!(entry.work, Attending::Run(_)),
        check_in: match &entry.window.check_in {
            CheckIn::Armed => None,
            CheckIn::Due => Some(CHECK_IN_DUE.into()),
            CheckIn::Fired => Some("checked in".into()),
        },
        unqualified: match qualifies {
            Qualifies::Yes => None,
            Qualifies::No(why) => Some(unqualified_text(why).into()),
        },
        rests_on: entry.phase().and_then(rests_on),
    }
}

/// What a declared subagent that is not running is attended for, as a
/// status row says it. An unsure park says the work may be the agent's
/// own: that is all the evidence could establish.
fn rests_on(phase: &Phase) -> Option<String> {
    match phase {
        Phase::Live | Phase::Ended => None,
        Phase::Unsettled { .. } => Some("may be running again".into()),
        Phase::Parked { on, sure } => {
            let tasks: Vec<String> = on
                .iter()
                .map(|task| {
                    let kind = task.kind.as_deref().unwrap_or("task");
                    match &task.description {
                        Some(description) => format!("{kind} \"{description}\""),
                        None => format!("{kind} {}", task.id),
                    }
                })
                .collect();
            let unsure = match sure {
                true => "",
                false => " (may be yours)",
            };
            Some(format!("waiting on {}{unsure}", tasks.join(", ")))
        }
    }
}

/// Why an entry covers nothing, as a status row says it.
pub(crate) fn unqualified_text(why: &Unqualified) -> &'static str {
    match why {
        Unqualified::ProcessGone => "process gone",
        Unqualified::ProcessUnknown => "process cannot be seen",
        Unqualified::PastDeadline => "past its deadline",
    }
}

#[cfg(test)]
#[path = "turn_custody_tests.rs"]
mod tests;
