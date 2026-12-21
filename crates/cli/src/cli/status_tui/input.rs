//! The input state machine: raw stdin → [`Key`], the [`Mode`] that owns
//! the keyboard (and its sub-states), and the PURE routing/decision
//! functions that map a key in a mode to an action the loop executes.
//! No IO — the effectful appliers (roster mutations) live in the loop
//! (the IO shell), so this whole module is unit-tested headless.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
    Quit,
    /// Space — page-down while scrolling the log; toggle auto on the
    /// selected agent while the agent panel is focused. Context-free
    /// parse; the loop resolves the meaning from focus.
    Space,
    /// Tab — move keyboard focus between the log and the agent panel.
    ///
    /// `a` is an ALIAS for this at the sites that want it, but it is
    /// no longer folded in here: the parser used to map both bytes to
    /// this one variant, which left every page unable to tell a
    /// navigation keypress from a letter. Pages that bind `a` to an
    /// action (the event page's ack, the purge chooser's
    /// artifacts-only) could not see it at all, and routing this
    /// variant to such an action would have made TAB perform it
    /// (tui-event-page-hotkeys).
    Focus,
    /// Esc — back out one level (leave the panel / cancel a picker or
    /// confirm).
    Escape,
    /// Enter — activate the row under the cursor (open the picker on
    /// "+ add", choose a candidate) or, in a confirm, follow the
    /// default.
    Enter,
    /// ← (left arrow) — back out of a document overlay; cycle the
    /// selected toggle on the agent-detail page; a no-op elsewhere.
    Left,
    /// → (right arrow) — cycle the selected toggle on the agent-detail
    /// page; a no-op elsewhere.
    Right,
    /// Backspace / DEL — remove the selected reviewer.
    Delete,
    /// `y` — confirm.
    Yes,
    /// `n` — decline.
    No,
    /// `o` — open the current page's object as its rendered HTML page in
    /// the browser (or a queue row's page from the panel).
    Html,
    /// `+` — nudge the selected queue row's priority number up (later).
    Plus,
    /// `-` — nudge the selected queue row's priority number down (sooner).
    Minus,
    /// Any other printable ASCII byte — mode-scoped hotkeys (the plan
    /// page's `s`/`f`/`c`/`p`/`b`) and, later, text input. Bound keys
    /// above parse FIRST; `Char` is strictly the fallback, so adding a
    /// binding never changes meaning under a mode that reads `Char`.
    Char(u8),
}

/// Which region (and sub-state) owns the keyboard. The backbone of key
/// routing: each key is interpreted in exactly ONE place per mode, so
/// an unbound key does nothing and a key can't mean two things at once.
/// `Confirm` as its own mode is what makes "Enter silently confirms a
/// destructive default" unwritable — Enter is resolved in one place.
///
/// `Copy` is preserved by storing INDICES (into `snapshot.agents` /
/// the freshly-read picker list), never owned labels; the label is
/// resolved at action time. A data-changing Refresh resets the picker/
/// confirm modes (see the Refresh arm) so an index can't act on a
/// reordered target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// Default: keys scroll the log.
    LogScroll,
    /// The agent panel owns the keys; `sel` is the cursor row. Rows are
    /// `agents` followed by the "+ add" row at index `agents.len()`.
    AgentPanel { sel: usize },
    /// Choosing a library agent to add; `sel` indexes the freshly-read
    /// candidate list the loop holds.
    AddPicker { sel: usize },
    /// The second step of adding a reviewer: WHAT they review.
    ///
    /// The tier used to be cycled with `←→` on the picker's rows —
    /// a choice among more than two, expressed as a hidden multi-key
    /// control on a row that was asking a different question. The row
    /// meant "this agent"; the arrows meant something else, and
    /// nothing on the row said so (one-menu-not-five).
    AddReviews {
        /// Who is being added.
        from: AddFrom,
        /// The coverage so far, as the roster spells it. Held as the
        /// SAME type the agent page toggles, so the two surfaces
        /// cannot mean different things by the same ticks.
        kind: crate::cli::teams_config::ReviewKind,
        sel: usize,
    },
    /// Typing the name of a clone. WHICH agent is cloned, and the name
    /// being typed, live in the loop's `clone_page`, set and cleared
    /// with this mode and the clone's `AddReviews` and `Confirm` steps.
    CloneName,
    /// Choosing the agent to swap IN for `out`. Same candidate list as
    /// `AddPicker` — library minus roster is exactly who may replace a
    /// member — with `out` indexing `snapshot.agents`.
    SwapPicker { out: usize, sel: usize },
    /// The per-agent detail/config page; `idx` is the agent in
    /// `snapshot.agents`, `sel` the cursor over its action menu.
    AgentDetail { idx: usize, sel: usize },
    /// A mutating decision is pending; the action carries the target by
    /// index.
    Confirm { action: ConfirmAction },
    /// The per-plan actions page (tui-plan-actions-page); `sel` is the
    /// cursor over its action menu. The plan's IDENTITY (stem) lives in
    /// the loop's `plan_page` — `Mode` stays `Copy`; the two are set and
    /// cleared together (invariant: `PlanDetail`/`PurgeChoice` ⟺
    /// `plan_page.is_some()`).
    PlanDetail { sel: usize },
    /// The purge second screen: artifacts-only vs drop-everything.
    PurgeChoice { sel: usize },
    /// The list of `.clank/drafts/`; `sel` is the cursor over it. Enter
    /// opens a draft's page, whose Back returns here.
    DraftsList { sel: usize },
    /// The agents configuring one source row's source.
    SourceMembers { sel: usize },
    /// The active timers, in [`active_timers`] order.
    TimersList { sel: usize },
    /// An event source's page; `sel` is the cursor over its rows, and
    /// `lift` how many lines the reader has scrolled above the window that
    /// keeps that row drawn, to read the configuration. WHICH source
    /// lives in the loop's `source_page`, set and cleared with this mode.
    SourcePage { sel: usize, lift: usize },
    /// A commit's page (every-object-in-the-tui-has-a-page); `sel` is
    /// the cursor over its rows. The commit lives in the loop's
    /// `commit_page`, set and cleared with this mode; while a plan page
    /// opened from it is up, it waits in `commit_beneath` for that
    /// page's Back.
    CommitPage { sel: usize },
    /// Typing the repo pause question. Deliberately NOT a
    /// `PlanInput`: a pause is repo state, so this mode must work
    /// with no plan page open (and with no plans at all).
    PauseInput,
    /// A pending block's page. WHICH ask, and the answer being typed,
    /// live in the loop's `block_page`, set and cleared with this mode.
    BlockPage,
    /// The github event page (tui-github-event-page); `sel` is the
    /// cursor over its action menu. The event's IDENTITY (retained
    /// member keys) lives in the loop's `event_page` — same
    /// set/clear-together invariant as `plan_page`.
    EventDetail { sel: usize },
    /// The open WAIT page: which agent's wait, and the cursor row on it.
    WaitDetail { agent: usize, sel: usize },
    /// The remote page (Enter on the remote row): the switch, the
    /// links in, and the token and sessions to revoke.
    RemotePage { sel: usize },
    /// The token's own page: the credential as content, and the one
    /// action that changes it. It is not a row on the remote page
    /// because reading a credential off a pane and rotating it are two
    /// interactions, and a menu row affords one (one-menu-not-five).
    TokenPage { scroll: usize },
    /// The open sessions, each revocable. A list to manage is a page.
    SessionsPage { sel: usize },
    /// A queued plan's priority. It used to be a row on the plan page
    /// changed with `←→` and `PgUp/PgDn`, whose four keys had to be
    /// taught in the footer because a row cannot teach them. A page
    /// can say what it does, and can be TYPED into
    /// (one-menu-not-five).
    PriorityPage { value: u16 },
    /// A one-line text input on the plan page (force-finish subject,
    /// squash message, block reason, drop type-to-confirm). The BUFFER
    /// lives in the loop's `plan_input` (Mode stays `Copy`); same
    /// set/clear-together invariant as `plan_page`.
    PlanInput { kind: PlanInputKind },
}

/// Who the "what do they review" step is adding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AddFrom {
    /// The library candidate at this index in the loop's list, as
    /// `AddPicker` used.
    Candidate(usize),
    /// The loop's `clone_page`.
    Clone,
}

/// A clone being set up from an agent's page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ClonePage {
    /// The agent being cloned, by label: a refresh can reorder the
    /// roster under an index.
    pub(super) from: String,
    pub(super) name: TextInput,
}

/// Why Enter on the clone's name is refused, shown as it is typed so
/// it is not learned only from a failed write.
pub(super) fn clone_name_refusal(
    name: &str,
    agents: &[crate::cli::status::AgentAutoRow],
) -> Option<String> {
    if name.is_empty() {
        return Some("type a name for the clone".to_string());
    }
    if let Err(e) = clank_core::ids::AgentLabel::parse(name) {
        return Some(format!("not a valid agent name: {e}"));
    }
    agents
        .iter()
        .any(|a| a.label == name)
        .then(|| format!("`{name}` is already on the roster"))
}

/// What the open plan-page input is FOR — picks the screen chrome, the
/// submit action, and the validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanInputKind {
    /// The WHAT subject for `finish --force`; the WHY paragraph is
    /// auto-provenance (gate state at bypass).
    ForceFinishSubject,
    /// The squash message for a finished plan (prefilled with the
    /// finalize commit's subject).
    SquashMessage,
}

/// Whether an agent has a pane with a running process, as the zellij
/// worker last reported it. `Unknown` is not `Missing`: outside zellij
/// or before a listing has answered there is nothing to say, and
/// nothing to reopen into (the-tui-knows-whether-a-pane-is-open).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presence {
    Live,
    Missing,
    Unknown,
}

/// One row of an agent's detail-page action menu (the actions are data
/// the cursor moves over, not a keymap). Availability depends on role
/// and on whether the agent has a live pane — see [`detail_actions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DetailAction {
    /// Arm/disarm the agent's auto-mode.
    ToggleAuto,
    /// The `commit` review checkbox — EXCLUSIVE: a commit-tier reviewer
    /// reviews every commit, subsuming the gate points, so ticking it
    /// grays out `plan`/`final`.
    TierCommit,
    /// The `plan` review checkbox (independent of `final`).
    TierPlan,
    /// The `final` review checkbox. `plan`+`final` together is what the
    /// roster calls `Gate` internally.
    TierFinal,
    /// Promote a reviewer to master (the core also demotes the old one).
    PromoteToMaster,
    /// The agent's facts, as a document that scrolls: the invocation
    /// is a configured command line with no bound relative to the
    /// pane, so it cannot be pinned beside a menu.
    Info,
    /// Replace this reviewer with another, keeping its role. Opens a
    /// picker: unlike every sibling action it needs a SECOND operand,
    /// since it acts on this agent AND an incoming one.
    Swap,
    /// Add a copy of this agent under a typed name, in a fork of its
    /// session.
    Clone,
    /// Discard the agent's bound session and pending fork (behind the
    /// confirm) — offered only while it has either.
    ClearSession,
    /// Bring back this agent's pane — offered only when the worker's
    /// last listing found no live one.
    Reopen,
    /// Remove the agent from the team (behind the confirm).
    Remove,
    /// Leave the detail page.
    Back,
}

/// The detail-page actions for `role`, in display order. Master gets a
/// reduced set (no review checkboxes / promote / remove): the UI hide is
/// primary, and the cores refuse anyway (defense in depth). Clearing the
/// session is there only while the agent is `clearable`; Reopen whenever the
/// workspace session has been found, independently of pane presence.
pub(super) fn detail_actions(
    role: crate::cli::teams_config::RosterRole,
    session_found: bool,
    clearable: bool,
) -> Vec<DetailAction> {
    use crate::cli::teams_config::RosterRole;
    use DetailAction::*;
    let reviewer = role != RosterRole::Master;
    let mut actions = vec![ToggleAuto];
    if reviewer {
        actions.extend([TierCommit, TierPlan, TierFinal]);
    }
    // `Info` is on EVERY role: an invocation is unbounded and cannot
    // sit on the page beside a menu, so the row that opens it is the
    // only way to read one (one-menu-not-five).
    actions.push(Info);
    if reviewer {
        actions.push(PromoteToMaster);
    }
    actions.push(Swap);
    actions.push(Clone);
    if clearable {
        actions.push(ClearSession);
    }
    if session_found {
        actions.push(Reopen);
    }
    if reviewer {
        actions.push(Remove);
    }
    actions.push(Back);
    actions
}

/// One row of the plan-actions page (tui-plan-actions-page). Rows are
/// data the cursor moves over; availability depends on the plan's
/// state — see [`plan_actions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanAction {
    /// Open the plan's rendered HTML page in the browser.
    OpenHtml,
    /// `stash push` the plan (active only) — behind a confirm.
    Stash,
    /// `finish --force` (active only): finalize past the review gate.
    ForceFinish,
    /// `purge --squash` a finished plan's range into one commit. Only
    /// offered when the range still has >1 commit.
    Squash,
    /// The danger door: opens the purge chooser (artifacts vs drop).
    Purge,
    /// A queued plan's priority — a VALUE row, changed in place with
    /// ←/→ (±10) and PgUp/PgDn (±100), never activated.
    Priority,
    /// Move a queued plan back to `.clank/drafts/` — behind a confirm.
    Unqueue,
    /// `queue promote` a queued plan — behind a confirm: it commits.
    Promote,
    /// `queue add` a draft — behind a confirm, as every write here is.
    QueueDraft,
    /// Queue a draft and promote it — behind a confirm: it commits.
    PromoteDraft,
    /// `stash pop` a stashed plan — behind a confirm, as stashing is.
    Restore,
    /// `stash drop` a stashed plan — behind a confirm, as every write
    /// on this page is. The only IRREVERSIBLE one: a stash's commits
    /// were rebased off the branch when it was pushed, so its
    /// protective ref is the sole thing holding them and the reflog
    /// does not have them. Every neighbour has a way back — `push` is
    /// undone by `pop`, `unqueue` keeps the body, even `purge --drop`
    /// leaves the reflog. This leaves nothing, which is the confirm's
    /// whole job to say.
    DropStash,
    /// Leave the page.
    Back,
}

/// The lifecycle the page OPENED on, with the facts that state's
/// actions need — derived by the loop from the snapshot (pure inputs,
/// so row derivation is unit-testable).
///
/// The variant is also the page's SOURCE: a refresh re-reads a queued
/// page from the queue, a stashed one from the stash and an
/// active/finished one from the plans, and never crosses. A queue entry
/// or a stash may share a stem with an active plan (`queue add` allows
/// it; only `promote` and `pop` refuse), so the stem alone cannot say
/// which the page is showing (a-queued-plan-has-a-page).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanPageState {
    /// Not started: a `.clank/queue/NNN-<name>.md` entry.
    Queued { priority: u16 },
    Active {
        /// The repo is paused by an unanswered block. Repo state, not
        /// the plan's — shown on this page only to explain why an
        /// active plan is not progressing. Pausing is driven by the
        /// global `b` key.
        repo_paused: bool,
    },
    Finished {
        /// The plan's range still spans >1 commit (squash is pointless
        /// on an already-collapsed plan).
        multi_commit: bool,
    },
    /// Set aside with `clank stash push`; its document is read from the
    /// stash (every-object-in-the-tui-has-a-page).
    Stashed,
    /// Not yet queued: a `.clank/drafts/<name>.md` idea.
    Draft,
}

impl PlanPageState {
    pub(super) fn is_queued(self) -> bool {
        matches!(self, PlanPageState::Queued { .. })
    }
}

/// The page's rows for a plan state, in display order. Inapplicable
/// actions are ABSENT, not grayed: the states are different pages, not
/// one form (finished plans can't stash/force-finish; active plans
/// can't squash).
pub(super) fn plan_actions(st: PlanPageState) -> Vec<PlanAction> {
    use PlanAction::*;
    // A draft has no html page; the generator writes none for it.
    if st == PlanPageState::Draft {
        return vec![QueueDraft, PromoteDraft, Back];
    }
    let mut v = vec![OpenHtml];
    match st {
        PlanPageState::Queued { .. } => v.extend([Priority, Unqueue, Promote]),
        PlanPageState::Active { .. } => v.extend([Stash, ForceFinish, Purge]),
        PlanPageState::Finished { multi_commit } => {
            if multi_commit {
                v.push(Squash);
            }
            v.push(Purge);
        }
        PlanPageState::Stashed => v.extend([Restore, DropStash]),
        PlanPageState::Draft => {}
    }
    v.push(Back);
    v
}

/// The plan page's direct hotkey for a key, if that action is present
/// on this page. `s` stash · `f` force-finish · `c` squash (collapse) ·
/// `p` purge, or promote on a queued or draft page (no two share a
/// page) · `u` unqueue · `e` enqueue a draft · `o` html — `q` stays
/// global quit, so queueing a draft is not `q`.
/// The key that names a plan row, for the row to display.
///
/// THE source: `plan_hotkey` reads it too, so a row cannot advertise a
/// key that fires something else. It did — the priority row showed `p`
/// while `p` opened promote, and hotkeys dispatch before the cursor
/// does, so the advertised key confirmed a different action entirely
/// (one-menu-not-five).
pub(super) fn plan_action_key(a: PlanAction) -> &'static str {
    use PlanAction::*;
    match a {
        OpenHtml => "o",
        Stash => "s",
        ForceFinish => "f",
        Squash => "c",
        Purge => "p",
        Promote => "p",
        PromoteDraft => "p",
        QueueDraft => "e",
        Unqueue => "u",
        Restore => "r",
        // `d` on its own, like every other write here. Obscuring the
        // key was considered and rejected: this page's safeguard is a
        // confirm that defaults to NO and spells out the consequence,
        // and `s` (stash) and `p` (the purge door) are single keys
        // already. A second, private rule for one action would make
        // the others read as safer than they are.
        DropStash => "d",
        // Not `p`: purge and promote have it, and a queued page offers
        // promote beside this very row.
        Priority => "v",
        // Reached by `esc`, which the hint carries; it has no letter
        // of its own to advertise.
        Back => "esc",
    }
}

/// Which source a source page shows: its owner and its log, never its
/// display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SourceRef {
    pub(super) agent: crate::cli::watch_store::Producer,
    pub(super) key: String,
}

impl SourceRef {
    pub(super) fn of(source: &crate::cli::source_status::ConfiguredSource) -> Self {
        Self {
            agent: source.agent.clone(),
            key: source.key.clone(),
        }
    }

    pub(super) fn find<'a>(
        &self,
        sources: &'a [crate::cli::source_status::ConfiguredSource],
    ) -> Option<&'a crate::cli::source_status::ConfiguredSource> {
        sources
            .iter()
            .find(|s| s.agent == self.agent && s.key == self.key)
    }
}

/// A source as the panel lists it: by what it is, every roster agent
/// configuring one of that name a member of it. Each member is still
/// its own source, with its own log, lease and producer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GroupRef {
    pub(super) backend: crate::cli::github::timeline::Backend,
    pub(super) name: String,
}

impl GroupRef {
    pub(super) fn of(source: &crate::cli::source_status::ConfiguredSource) -> Self {
        Self {
            backend: source.backend,
            name: source.name.clone(),
        }
    }

    pub(super) fn members<'a>(
        &self,
        sources: &'a [crate::cli::source_status::ConfiguredSource],
    ) -> Vec<&'a crate::cli::source_status::ConfiguredSource> {
        sources
            .iter()
            .filter(|s| GroupRef::of(s) == *self)
            .collect()
    }
}

/// The panel's source rows, in the order the sources are listed. Timers
/// have their one row of their own.
pub(super) fn source_groups(
    sources: &[crate::cli::source_status::ConfiguredSource],
) -> Vec<GroupRef> {
    let mut out: Vec<GroupRef> = Vec::new();
    for source in sources.iter().filter(|s| s.timer.is_none()) {
        let group = GroupRef::of(source);
        if !out.contains(&group) {
            out.push(group);
        }
    }
    out
}

/// The active timers as their list shows them: unreadable ones first,
/// then by when they are due (owed ones, being past, before scheduled
/// ones), then those awaiting an ack. The order is the clock's to judge
/// only through each timer's own absolute time, so a due time passing
/// moves nothing.
pub(super) fn active_timers(
    sources: &[crate::cli::source_status::ConfiguredSource],
) -> Vec<&crate::cli::source_status::ConfiguredSource> {
    use crate::cli::timer_source::TimerState;
    let rank = |s: &crate::cli::source_status::ConfiguredSource| match &s.timer {
        Some(TimerState::Unknown(_)) => (0, 0),
        Some(TimerState::Due(at)) => (1, *at),
        _ => (2, 0),
    };
    let mut timers: Vec<_> = sources.iter().filter(|s| s.timer.is_some()).collect();
    timers.sort_by(|a, b| (rank(a), &a.name, &a.agent).cmp(&(rank(b), &b.name, &b.agent)));
    timers
}

/// Where a list of sources' cursor lands after a refresh: on the source
/// it was on, wherever it moved; on the same row, or the last, only when
/// that source is gone.
pub(super) fn rebind_list_sel(
    sel: usize,
    selected: Option<&SourceRef>,
    members: &[&crate::cli::source_status::ConfiguredSource],
) -> usize {
    selected
        .and_then(|r| members.iter().position(|s| SourceRef::of(s) == *r))
        .unwrap_or_else(|| sel.min(members.len().saturating_sub(1)))
}

/// A source page's selectable rows, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceRow {
    /// Restart its producer, for a command source the monitor hosts.
    Restart,
    /// One of its events, by position in the snapshot's events.
    Event(usize),
}

/// The rows: Restart when it applies, then its events newest first.
pub(super) fn source_rows(restartable: bool, events_newest_first: &[usize]) -> Vec<SourceRow> {
    restartable
        .then_some(SourceRow::Restart)
        .into_iter()
        .chain(events_newest_first.iter().map(|i| SourceRow::Event(*i)))
        .collect()
}

/// What a source page's cursor is on, by identity: kept across a
/// refresh, which reorders events as new ones arrive and can take
/// Restart away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SourcePick {
    Restart,
    Event(crate::cli::github::timeline::EventKey),
}

pub(super) fn source_pick(
    rows: &[SourceRow],
    sel: usize,
    events: &[crate::cli::github::timeline::MergedEvent],
) -> Option<SourcePick> {
    match rows.get(sel)? {
        SourceRow::Restart => Some(SourcePick::Restart),
        SourceRow::Event(at) => events
            .get(*at)?
            .page_keys()
            .into_iter()
            .next()
            .map(SourcePick::Event),
    }
}

/// Where the cursor lands after a refresh: on what it was on, or on the
/// same row, or the last, only when that is gone.
pub(super) fn rebind_source_sel(
    pick: Option<&SourcePick>,
    sel: usize,
    rows: &[SourceRow],
    events: &[crate::cli::github::timeline::MergedEvent],
) -> usize {
    pick.and_then(|pick| {
        rows.iter().position(|row| match (row, pick) {
            (SourceRow::Restart, SourcePick::Restart) => true,
            (SourceRow::Event(at), SourcePick::Event(key)) => {
                events.get(*at).is_some_and(|e| e.has_page_key(key))
            }
            _ => false,
        })
    })
    .unwrap_or_else(|| sel.min(rows.len().saturating_sub(1)))
}

/// What a key does on a source page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceNav {
    /// Move the cursor, bringing its row back into view.
    Sel(usize),
    /// Scroll this many lines further up the page.
    Lift(usize),
    Act(SourceRow),
    Back,
    Quit,
    None,
}

/// A source page's cursor and lift after a move or a scroll: a move
/// brings its row back into view; a scroll goes further up.
pub(super) fn source_moved(sel: usize, lift: usize, nav: SourceNav) -> Option<(usize, usize)> {
    match nav {
        SourceNav::Sel(x) => Some((x, 0)),
        SourceNav::Lift(n) => Some((sel, lift.saturating_add(n))),
        _ => None,
    }
}

/// How far one page-up scrolls a source page.
pub(super) const SOURCE_PAGE_STEP: usize = 8;

pub(super) fn source_nav(sel: usize, rows: &[SourceRow], key: Key) -> SourceNav {
    match key {
        Key::Quit => SourceNav::Quit,
        Key::Escape | Key::Left | Key::Focus | Key::Char(b'a') => SourceNav::Back,
        Key::Up if sel == 0 => SourceNav::Lift(1),
        Key::Up => SourceNav::Sel(move_selection(sel, rows.len(), false)),
        Key::Down => SourceNav::Sel(move_selection(sel, rows.len(), true)),
        Key::PageUp => SourceNav::Lift(SOURCE_PAGE_STEP),
        Key::Top => SourceNav::Lift(usize::MAX),
        Key::PageDown | Key::Bottom => SourceNav::Sel(sel),
        Key::Char(b'r') if rows.contains(&SourceRow::Restart) => SourceNav::Act(SourceRow::Restart),
        Key::Enter | Key::Right => rows
            .get(sel)
            .map_or(SourceNav::None, |r| SourceNav::Act(*r)),
        _ => SourceNav::None,
    }
}

/// What a key does on a list page: the drafts, a source's agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ListNav {
    Sel(usize),
    Open(usize),
    Back,
    Quit,
    None,
}

/// Where the drafts cursor lands after a refresh: on the draft it was
/// on, wherever it moved; on the same row, or the last, only when that
/// draft is gone.
pub(super) fn rebind_draft_sel(
    sel: usize,
    selected: Option<&std::path::Path>,
    drafts: &[crate::cli::queue::Draft],
) -> usize {
    selected
        .and_then(|path| drafts.iter().position(|d| d.path == path))
        .unwrap_or_else(|| sel.min(drafts.len().saturating_sub(1)))
}

/// Whether `key` in the log asks the keeper to attempt a monitor: `m`, and
/// only while none could be attached. Nothing else does.
pub(super) fn retries_monitor(key: Key, unattached: bool) -> bool {
    unattached && key == Key::Char(b'm')
}

/// Whether `key` in the log asks to watch the installation again: `w`,
/// and only while it cannot be watched.
pub(super) fn rewatches_installs(key: Key, lost: bool) -> bool {
    lost && key == Key::Char(b'w')
}

/// Whether `key` in the log asks for a failed rebuild to be tried again:
/// `s`, and only while the last one failed.
pub(super) fn retries_rebuild(key: Key, failing: bool) -> bool {
    failing && key == Key::Char(b's')
}

pub(super) fn list_nav(sel: usize, len: usize, key: Key) -> ListNav {
    match key {
        Key::Quit => ListNav::Quit,
        Key::Escape | Key::Left | Key::Focus | Key::Char(b'a') => ListNav::Back,
        Key::Up => ListNav::Sel(move_selection(sel, len, false)),
        Key::Down => ListNav::Sel(move_selection(sel, len, true)),
        Key::Enter | Key::Right if sel < len => ListNav::Open(sel),
        _ => ListNav::None,
    }
}

pub(super) fn plan_hotkey(key: Key, actions: &[PlanAction]) -> Option<PlanAction> {
    let want = match key {
        Key::Html => "o",
        Key::Char(c) => {
            let s = [c];
            match std::str::from_utf8(&s) {
                Ok(_) => match c {
                    b's' | b'f' | b'c' | b'p' | b'u' | b'r' | b'v' | b'd' | b'e' => match c {
                        b'e' => "e",
                        b's' => "s",
                        b'f' => "f",
                        b'c' => "c",
                        b'p' => "p",
                        b'u' => "u",
                        b'r' => "r",
                        b'd' => "d",
                        _ => "v",
                    },
                    _ => return None,
                },
                Err(_) => return None,
            }
        }
        _ => return None,
    };
    // `p` names three rows, and only one of them is ever on a page.
    actions
        .iter()
        .copied()
        .find(|a| plan_action_key(*a) == want)
}

/// A key pressed on the agent page → the row it belongs to, when that
/// row is on this page.
///
/// The agent page had no row keys at all while the plan and event pages
/// bound theirs, which is half of why the three looked like three
/// different products (one-menu-not-five). Same shape as
/// [`plan_hotkey`]: a key names rows, and only a row actually present
/// answers.
pub(super) fn detail_hotkey(key: Key, actions: &[DetailAction]) -> Option<DetailAction> {
    use DetailAction::*;
    let wants: &[DetailAction] = match key {
        // NOT `a`, which is this TUI's back key everywhere — including
        // three lines below, where the agent page reads it as Back.
        Key::Char(b't') => &[ToggleAuto],
        Key::Char(b'c') => &[TierCommit],
        Key::Char(b'p') => &[TierPlan],
        Key::Char(b'f') => &[TierFinal],
        Key::Char(b'm') => &[PromoteToMaster],
        Key::Char(b's') => &[Swap],
        Key::Char(b'l') => &[Clone],
        Key::Char(b'i') => &[Info],
        Key::Char(b'u') => &[ClearSession],
        Key::Char(b'r') => &[Reopen],
        Key::Char(b'x') => &[Remove],
        _ => return None,
    };
    wants.iter().copied().find(|w| actions.contains(w))
}

/// The key that names a row on the agent page, for the row to display.
/// The binding above and this label are ONE fact; a row whose key does
/// nothing is worse than a row with no key.
pub(super) fn detail_action_key(a: DetailAction) -> &'static str {
    use DetailAction::*;
    match a {
        ToggleAuto => "t",
        TierCommit => "c",
        TierPlan => "p",
        TierFinal => "f",
        PromoteToMaster => "m",
        Swap => "s",
        Clone => "l",
        Info => "i",
        ClearSession => "u",
        Reopen => "r",
        Remove => "x",
        Back => "esc",
    }
}

/// One keypress on the plan page → what the loop should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanNav {
    Sel(usize),
    Act(PlanAction),
    /// Open the priority page. The value is not changed here: four
    /// keys on a row have to be taught in the footer, and a page can
    /// say what it does (one-menu-not-five).
    Priority,
    /// Scroll the plan-document body below the buttons (↑↓ stay on
    /// button selection; paging keys own the document).
    Scroll(i32),
    Back,
    None,
}

pub(super) fn plan_detail_nav(
    sel: usize,
    actions: &[PlanAction],
    key: Key,
    page: usize,
    scroll: usize,
) -> PlanNav {
    if let Some(a) = plan_hotkey(key, actions) {
        return PlanNav::Act(a);
    }
    match page_move(sel, document_focus(actions), key, page, scroll) {
        Some(PageMove::Sel(x)) => return PlanNav::Sel(x),
        Some(PageMove::Scroll(d)) => return PlanNav::Scroll(d),
        None => {}
    }
    // The priority row is a VALUE, not a button: it opens the page
    // that owns the number, so it needs no keys of its own.
    let on_value = actions.get(sel) == Some(&PlanAction::Priority);
    match key {
        Key::Enter if on_value => PlanNav::Priority,
        Key::Enter => actions.get(sel).map_or(PlanNav::None, |a| PlanNav::Act(*a)),
        Key::Escape => PlanNav::Back,
        _ => PlanNav::None,
    }
}

/// A cursor or scroll move on a page that is a menu over a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PageMove {
    Sel(usize),
    Scroll(i32),
}

/// The move `key` makes on a menu-over-document page whose document
/// focus is `doc`; `None` when the key is not a move.
///
/// The options→document crossing mirrors the panel↔log model: ↓ walks
/// the buttons, then moves FOCUS into the document — where no button
/// is highlighted and Enter has no target — and only then scrolls it;
/// ↑ climbs back out through the document's top. Keeping the cursor on
/// the last button while the document scrolled left `esc back` lit for
/// the whole read, with Enter primed to fire it
/// (the-plan-page-cursor-enters-the-document).
pub(super) fn page_move(
    sel: usize,
    doc: usize,
    key: Key,
    page: usize,
    scroll: usize,
) -> Option<PageMove> {
    let page = page as i32;
    Some(match key {
        Key::Up if sel == doc && scroll > 0 => PageMove::Scroll(-1),
        Key::Up => PageMove::Sel(sel.saturating_sub(1)),
        Key::Down if sel < doc => PageMove::Sel(sel + 1),
        Key::Down => PageMove::Scroll(1),
        Key::PageUp => PageMove::Scroll(-page),
        Key::Space | Key::PageDown => PageMove::Scroll(page),
        _ => return None,
    })
}

/// The queue entry a queued page means, among `items` keyed as
/// `(name, path)`.
///
/// The entry's identity is its FILE. The parse is lenient — `foo.md`,
/// `1-foo.md`, `001-foo.md`, `100-foo.md` all read as name `foo`,
/// the first three even as one priority — and `scan_queue` keeps
/// every file, so nothing parsed from the name can tell two entries
/// apart: only the path can. The exact path wins; when it is gone
/// (renamed from a shell while the page was open) the name is
/// followed only if it is now UNAMBIGUOUS, and two survivors close
/// the page rather than guess (codex on 2b35cb8, 791a448).
pub(super) fn resolve_queued<'a, T>(
    items: &'a [T],
    name: &str,
    path: &std::path::Path,
    key: impl Fn(&T) -> (&str, &std::path::Path),
) -> Option<&'a T> {
    if let Some(exact) = items.iter().find(|i| key(i).1 == path) {
        return Some(exact);
    }
    let mut same_name = items.iter().filter(|i| key(i).0 == name);
    let only = same_name.next()?;
    same_name.next().is_none().then_some(only)
}

/// A page's cursor position for the DOCUMENT: one past the last
/// button. A real focus position, like the log is for the panel, not a
/// button that happens to scroll.
pub(super) fn document_focus<A>(actions: &[A]) -> usize {
    actions.len()
}

/// Carry a page's cursor across a refresh by the ACTION under it,
/// never its index: the list changes shape when a plan finishes
/// (`ForceFinish` leaves, `Squash` may arrive), and a clamped index
/// that was on `ForceFinish` lands on `Purge` — the next Enter would
/// run a destructive action the operator never saw selected (codex on
/// 40e5d34). Document focus stays document focus at the new length; a
/// vanished action falls back to it, the one position with no Enter
/// target.
pub(super) fn rebind_page_sel<A: PartialEq>(before: &[A], sel: usize, after: &[A]) -> usize {
    match before.get(sel) {
        Some(want) => after
            .iter()
            .position(|a| a == want)
            .unwrap_or_else(|| document_focus(after)),
        None => document_focus(after),
    }
}

/// The purge chooser's rows: artifacts-only, drop-everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PurgeChoice {
    Artifacts,
    Drop,
    Back,
}

pub(super) fn purge_choice_nav(sel: usize, key: Key) -> PlanNavPurge {
    match key {
        Key::Char(b'a') => PlanNavPurge::Choose(PurgeChoice::Artifacts),
        Key::Char(b'd') => PlanNavPurge::Choose(PurgeChoice::Drop),
        Key::Up => PlanNavPurge::Sel(sel.saturating_sub(1)),
        Key::Down => PlanNavPurge::Sel((sel + 1).min(1)),
        Key::Enter => PlanNavPurge::Choose(if sel == 0 {
            PurgeChoice::Artifacts
        } else {
            PurgeChoice::Drop
        }),
        Key::Escape => PlanNavPurge::Choose(PurgeChoice::Back),
        _ => PlanNavPurge::None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanNavPurge {
    Sel(usize),
    Choose(PurgeChoice),
    None,
}

/// A one-line ASCII text input: buffer + byte cursor. ASCII-only by
/// construction (the parser only emits printable ASCII `Char`s; the
/// 16-byte stdin reads can split multibyte sequences, so non-ASCII is
/// deliberately out of scope for now) — every byte index is a char
/// boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct TextInput {
    pub(super) buf: String,
    pub(super) cursor: usize,
}

impl TextInput {
    pub(super) fn prefilled(text: &str) -> Self {
        Self {
            buf: text.to_string(),
            cursor: text.len(),
        }
    }
}

/// What one text keystroke did to the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InputNav {
    /// Enter — the caller validates + acts on `input.buf`.
    Submit,
    /// Esc — abandon the input.
    Cancel,
    None,
}

/// Compose the TUI squash message: typed subject + the plan's OWN WHY
/// (the finalize commit's body). finish's validator demands a
/// subject AND a `\n\n`-separated body (tui-squash-message-body: the
/// raw one-line input was rejected unconditionally — the flow was
/// dead on arrival). Legacy plans finished before mandatory messages
/// have no body — a provenance line passes validation and is honest
/// about why no richer WHY exists.
pub(crate) fn compose_squash_message(
    subject: &str,
    finalize_body: &str,
    provenance: &str,
) -> String {
    let body = finalize_body.trim();
    let why = if body.is_empty() { provenance } else { body };
    format!("{subject}\n\n{why}")
}

/// The TUI's provenance line for a squash whose finalize predates
/// mandatory finish messages (no WHY body to carry).
pub(super) const TUI_SQUASH_PROVENANCE: &str = "collapsed to one commit from clank tui; \
     the original finish predates mandatory finish messages.";

/// Apply one [`TextKey`] to the input. Pure; the caller owns what
/// Submit/Cancel mean for its screen.
pub(super) fn text_input_nav(input: &mut TextInput, k: TextKey) -> InputNav {
    match k {
        TextKey::Enter => InputNav::Submit,
        TextKey::Esc => InputNav::Cancel,
        TextKey::Char(c) if (0x20..0x7f).contains(&c) => {
            input.buf.insert(input.cursor, c as char);
            input.cursor += 1;
            InputNav::None
        }
        TextKey::Backspace => {
            if input.cursor > 0 {
                input.cursor -= 1;
                input.buf.remove(input.cursor);
            }
            InputNav::None
        }
        TextKey::Left => {
            input.cursor = input.cursor.saturating_sub(1);
            InputNav::None
        }
        TextKey::Right => {
            input.cursor = (input.cursor + 1).min(input.buf.len());
            InputNav::None
        }
        TextKey::Char(_) | TextKey::Ignore => InputNav::None,
    }
}

/// A non-master agent's checkbox state, `(commit, plan, final)`. The
/// five `ReviewKind`s map 1:1 onto the reachable states — `Gate` IS
/// `plan`+`final`, `Standby` is none ticked; the checkboxes expose the
/// model the roster already has.
pub(super) fn tier_boxes(kind: crate::cli::teams_config::ReviewKind) -> (bool, bool, bool) {
    use crate::cli::teams_config::ReviewKind::*;
    match kind {
        Commit => (true, false, false),
        Plan => (false, true, false),
        Final => (false, false, true),
        Gate => (false, true, true),
        Standby => (false, false, false),
    }
}

/// The review kind after toggling one checkbox — `None` = not a
/// checkbox. Rules: `commit` is exclusive (ticking it clears
/// `plan`/`final`; ticking `plan`/`final` while in commit mode LEAVES
/// commit mode); and unticking the last box leaves the agent reviewing
/// nothing, which is standby.
pub(super) fn tier_after_toggle(
    current: crate::cli::teams_config::ReviewKind,
    action: DetailAction,
) -> Option<crate::cli::teams_config::ReviewKind> {
    use crate::cli::teams_config::ReviewKind::*;
    let (commit, plan, final_) = tier_boxes(current);
    match action {
        DetailAction::TierCommit => Some(if commit { Standby } else { Commit }),
        DetailAction::TierPlan => match (commit, plan, final_) {
            (true, _, _) => Some(Plan),
            (false, true, true) => Some(Final),
            (false, true, false) => Some(Standby),
            (false, false, _) => Some(if final_ { Gate } else { Plan }),
        },
        DetailAction::TierFinal => match (commit, final_, plan) {
            (true, _, _) => Some(Final),
            (false, true, true) => Some(Plan),
            (false, true, false) => Some(Standby),
            (false, false, _) => Some(if plan { Gate } else { Final }),
        },
        _ => None,
    }
}

/// A roster role's `ReviewKind` — `None` for master (no review tier).
pub(super) fn role_review_kind(
    role: crate::cli::teams_config::RosterRole,
) -> Option<crate::cli::teams_config::ReviewKind> {
    use crate::cli::teams_config::{ReviewKind, RosterRole};
    match role {
        RosterRole::Master => None,
        RosterRole::Commit => Some(ReviewKind::Commit),
        RosterRole::Plan => Some(ReviewKind::Plan),
        RosterRole::Final => Some(ReviewKind::Final),
        RosterRole::Gate => Some(ReviewKind::Gate),
        RosterRole::Standby => Some(ReviewKind::Standby),
    }
}

/// The roster role a `ReviewKind` persists as (for in-place snapshot
/// updates after a tier edit).
pub(super) fn review_kind_role(
    kind: crate::cli::teams_config::ReviewKind,
) -> crate::cli::teams_config::RosterRole {
    use crate::cli::teams_config::{ReviewKind, RosterRole};
    match kind {
        ReviewKind::Commit => RosterRole::Commit,
        ReviewKind::Plan => RosterRole::Plan,
        ReviewKind::Final => RosterRole::Final,
        ReviewKind::Gate => RosterRole::Gate,
        ReviewKind::Standby => RosterRole::Standby,
    }
}

/// What a detail-page keystroke means — PURE, like `agent_panel_action`:
/// the loop executes the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DetailNav {
    None,
    Quit,
    /// Esc/Tab — return to the panel.
    Back,
    /// Move the action cursor to this row.
    MoveCursor(usize),
    /// Activate the action under the cursor.
    Activate(DetailAction),
}

/// What the panel cursor was ON, by IDENTITY rather than position.
///
/// A refresh rebuilds the row list, and positions move: a wait
/// appearing above the cursor shifts every row after it, and the old
/// arithmetic (`agents_len + 1 + i` for stash, the same for queue)
/// could not see waits at all. Captured before the rebuild, located
/// after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PanelAnchor {
    Agent(String),
    /// The wait belonging to that agent.
    /// A wait, by its full attendance INSTANCE. The owning agent's
    /// label alone would rebind onto a REPLACEMENT attendance for the
    /// same agent — a different wait wearing the same row.
    Wait {
        label: String,
        task: String,
        at: String,
    },
    Add,
    Remote,
    Stash(String),
    Queue(String),
    Drafts,
    /// A source row, by what the source is.
    Source(GroupRef),
    Timers,
}

/// What the cursor is on now, for re-locating after a refresh.
pub(super) fn capture_anchor(
    sel: usize,
    rows: &[PanelRow],
    agents: &[crate::cli::status::AgentAutoRow],
    stash_stems: &[String],
    queue_names: &[String],
    sources: &[crate::cli::source_status::ConfiguredSource],
) -> PanelAnchor {
    match rows.get(sel) {
        Some(PanelRow::Agent(i)) => agents
            .get(*i)
            .map(|a| PanelAnchor::Agent(a.label.clone()))
            .unwrap_or(PanelAnchor::Add),
        // The full instance: a replacement attendance under the same
        // agent is a different wait and must not inherit this cursor.
        Some(PanelRow::Wait(i)) => agents
            .get(*i)
            .and_then(|a| {
                a.primary_wait().map(|att| PanelAnchor::Wait {
                    label: a.label.clone(),
                    task: att.task.clone(),
                    at: att.at.clone(),
                })
            })
            .unwrap_or(PanelAnchor::Add),
        Some(PanelRow::Stash(i)) => stash_stems
            .get(*i)
            .map(|n| PanelAnchor::Stash(n.clone()))
            .unwrap_or(PanelAnchor::Add),
        Some(PanelRow::Queue(i)) => queue_names
            .get(*i)
            .map(|n| PanelAnchor::Queue(n.clone()))
            .unwrap_or(PanelAnchor::Add),
        Some(PanelRow::Remote) => PanelAnchor::Remote,
        Some(PanelRow::Drafts) => PanelAnchor::Drafts,
        Some(PanelRow::Timers) => PanelAnchor::Timers,
        Some(PanelRow::Source(i)) => source_groups(sources)
            .get(*i)
            .map(|g| PanelAnchor::Source(g.clone()))
            .unwrap_or(PanelAnchor::Add),
        _ => PanelAnchor::Add,
    }
}

/// Where that anchor sits in the rebuilt list.
///
/// A vanished wait falls back to its OWNING AGENT rather than to the
/// add row: the agent is still there and is what the wait hung under,
/// so that is where the user's attention already is. Everything else
/// that vanishes drops to "+ add".
pub(super) fn rebind_anchor(
    anchor: &PanelAnchor,
    rows: &[PanelRow],
    agents: &[crate::cli::status::AgentAutoRow],
    stash_stems: &[String],
    queue_names: &[String],
    sources: &[crate::cli::source_status::ConfiguredSource],
) -> usize {
    let find = |want: PanelRow| rows.iter().position(|r| *r == want);
    let by_label = |label: &str| agents.iter().position(|a| a.label == label);
    let at = match anchor {
        PanelAnchor::Agent(label) => by_label(label).and_then(|i| find(PanelRow::Agent(i))),
        // The SAME attendance, or else the agent it hung under. A
        // replacement is a DIFFERENT wait and must not inherit this
        // cursor.
        PanelAnchor::Wait { label, task, at } => by_label(label).and_then(|i| {
            let same = agents[i]
                .attending
                .iter()
                .any(|c| &c.task == task && &c.at == at);
            same.then(|| find(PanelRow::Wait(i)))
                .flatten()
                .or_else(|| find(PanelRow::Agent(i)))
        }),
        PanelAnchor::Stash(name) => stash_stems
            .iter()
            .position(|n| n == name)
            .and_then(|i| find(PanelRow::Stash(i))),
        PanelAnchor::Queue(name) => queue_names
            .iter()
            .position(|n| n == name)
            .and_then(|i| find(PanelRow::Queue(i))),
        PanelAnchor::Remote => find(PanelRow::Remote),
        PanelAnchor::Drafts => find(PanelRow::Drafts),
        PanelAnchor::Timers => find(PanelRow::Timers),
        PanelAnchor::Source(group) => source_groups(sources)
            .iter()
            .position(|g| g == group)
            .and_then(|i| find(PanelRow::Source(i))),
        PanelAnchor::Add => None,
    };
    at.unwrap_or_else(|| add_row_index(rows))
}

/// Re-locate an open detail page by LABEL after a roster rebuild:
/// the same agent's new index, or `None` if it's gone (close the page).
/// Identity is by label, never by a kept index — an external promote /
/// tier change reorders rows, so a kept index could retarget a
/// different agent.
pub(super) fn relocate_detail(
    label: &str,
    agents: &[crate::cli::status::AgentAutoRow],
) -> Option<usize> {
    agents.iter().position(|a| a.label == label)
}

/// A value-bearing row that ←/→ may flip in place (vs an action row that
/// only Enter/Space activates). All toggles are flips (auto on/off, a
/// checkbox tick/untick), so the flip is direction-agnostic.
pub(super) fn is_toggle(action: DetailAction) -> bool {
    matches!(
        action,
        DetailAction::ToggleAuto
            | DetailAction::TierCommit
            | DetailAction::TierPlan
            | DetailAction::TierFinal
    )
}

/// Pure key routing for the detail page. ↑↓ move the cursor; ←/→/␣ "change"
/// — they flip ONLY a toggle row (a no-op on an action row), so a stray
/// directional or space key can never fire the destructive `Remove` or
/// `PromoteToMaster`; only `Enter` "selects" (activates) an action. This
/// matches the hint exactly (←→ ␣ change · ⏎ select).
/// A row on the WAIT page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitAction {
    /// SIGTERM the recorded process — the one destructive action here,
    /// offered only when the process can still be identified.
    Kill,
    Back,
}

/// The wait page's actions. `killable` is false whenever the process
/// cannot be identified — no pid, a dead one, a record predating the
/// identity token, or a token that no longer matches the pid. The row
/// is then ABSENT rather than shown-and-inert: a control that cannot
/// work teaches nothing, and the page says why in its body.
pub(super) fn wait_actions(killable: bool) -> Vec<WaitAction> {
    if killable {
        vec![WaitAction::Kill, WaitAction::Back]
    } else {
        vec![WaitAction::Back]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitNav {
    Quit,
    Back,
    MoveCursor(usize),
    Kill,
    Refresh,
    FullCommand,
    Scroll(i32),
    Top,
    Bottom,
    None,
}

pub(super) fn wait_page_nav(sel: usize, actions: &[WaitAction], key: Key) -> WaitNav {
    match key {
        Key::Quit => WaitNav::Quit,
        Key::Escape | Key::Focus | Key::Char(b'a') => WaitNav::Back,
        Key::Char(b'r') => WaitNav::Refresh,
        Key::Char(b'c') => WaitNav::FullCommand,
        Key::PageUp => WaitNav::Scroll(-1),
        Key::PageDown | Key::Space => WaitNav::Scroll(1),
        Key::Top => WaitNav::Top,
        Key::Bottom => WaitNav::Bottom,
        Key::Up => WaitNav::MoveCursor(move_selection(sel, actions.len(), false)),
        Key::Down => WaitNav::MoveCursor(move_selection(sel, actions.len(), true)),
        Key::Enter => match actions.get(sel) {
            Some(WaitAction::Kill) => WaitNav::Kill,
            _ => WaitNav::Back,
        },
        _ => WaitNav::None,
    }
}

/// A row on the REMOTE page. A session row carries the IDENTITY it
/// was drawn with, not a position: the door's list can change under
/// the page — another TUI's revocation, an expiry — and Backspace
/// must revoke what was shown, or nothing, never a successor that
/// slid into its place (codex on f657b4d).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RemoteAction {
    Switch,
    /// The browser, through a login link; only while on.
    Open,
    /// A link for the phone, as a QR; only while on.
    Phone,
    /// Opens the token page. The credential itself is not a row: it
    /// used to wrap its own characters into this list, so selectable
    /// and unselectable lines shared one sequence with only the
    /// selection band to tell them apart (one-menu-not-five).
    Token,
    /// Opens the sessions page. Each open session used to be a row
    /// here, pushing its own heading into the menu.
    Sessions,
}

/// The remote page's rows. The two links are ABSENT while the
/// remote is off rather than shown and inert: there is no URL to
/// link into. Token and session controls belong only to the owned
/// default host.
pub(super) fn remote_actions_for(on: bool, admin: bool) -> Vec<RemoteAction> {
    let mut out = vec![RemoteAction::Switch];
    if on {
        out.push(RemoteAction::Open);
        out.push(RemoteAction::Phone);
    }
    if admin {
        out.push(RemoteAction::Token);
        out.push(RemoteAction::Sessions);
    }
    // No `back` row: `esc` is already the way out and already in the
    // hint, and a row that duplicates a key is a row that can be
    // selected by accident.
    out
}

/// The key that names a remote row, for the row to display. The
/// binding below and this label are ONE fact.
pub(super) fn remote_action_key(a: &RemoteAction) -> &'static str {
    match a {
        RemoteAction::Switch => "r",
        RemoteAction::Open => "o",
        RemoteAction::Phone => "p",
        RemoteAction::Token => "t",
        RemoteAction::Sessions => "s",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RemoteNav {
    None,
    Quit,
    Back,
    MoveCursor(usize),
    Activate(RemoteAction),
}

pub(super) fn remote_page_nav(sel: usize, actions: &[RemoteAction], key: Key) -> RemoteNav {
    let current = actions.get(sel).cloned();
    let hotkey = |k: &'static str| actions.iter().find(|a| remote_action_key(a) == k).cloned();
    match key {
        Key::Quit => RemoteNav::Quit,
        Key::Escape | Key::Focus | Key::Char(b'a') => RemoteNav::Back,
        Key::Up => RemoteNav::MoveCursor(move_selection(sel, actions.len(), false)),
        Key::Down => RemoteNav::MoveCursor(move_selection(sel, actions.len(), true)),
        Key::Enter => match current {
            Some(a) => RemoteNav::Activate(a),
            None => RemoteNav::None,
        },
        // Every row's key fires it from anywhere. `Space` ticks the
        // switch, which is the page's one checkbox.
        Key::Space => RemoteNav::Activate(RemoteAction::Switch),
        Key::Html => match hotkey("o") {
            Some(a) => RemoteNav::Activate(a),
            None => RemoteNav::None,
        },
        Key::Char(c) => match hotkey(match c {
            b'r' => "r",
            b'p' => "p",
            b't' => "t",
            b's' => "s",
            _ => return RemoteNav::None,
        }) {
            Some(a) => RemoteNav::Activate(a),
            None => RemoteNav::None,
        },
        _ => RemoteNav::None,
    }
}

/// The rows of the "what do they review" step: the same three
/// checkboxes the agent page has, then the row that commits.
pub(super) fn add_review_rows() -> Vec<DetailAction> {
    vec![
        DetailAction::TierCommit,
        DetailAction::TierPlan,
        DetailAction::TierFinal,
    ]
}

/// What one key does on that step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AddReviewNav {
    None,
    Quit,
    /// Back to choosing WHO, with nothing written.
    Back,
    MoveCursor(usize),
    /// Tick a box; the exclusivity is the roster's, not this page's.
    Toggle(DetailAction),
    /// Add them, with the coverage as it stands.
    Confirm,
}

pub(super) fn add_review_nav(sel: usize, key: Key) -> AddReviewNav {
    let rows = add_review_rows();
    match key {
        Key::Quit => AddReviewNav::Quit,
        Key::Escape | Key::Focus | Key::Char(b'a') | Key::Left => AddReviewNav::Back,
        Key::Up => AddReviewNav::MoveCursor(move_selection(sel, rows.len(), false)),
        Key::Down => AddReviewNav::MoveCursor(move_selection(sel, rows.len(), true)),
        Key::Space | Key::Right => match rows.get(sel) {
            Some(a) => AddReviewNav::Toggle(*a),
            None => AddReviewNav::None,
        },
        // The row keys are the agent page's, so the two steps are
        // learned once.
        Key::Char(c) => match rows
            .iter()
            .find(|a| detail_action_key(**a).as_bytes() == [c])
        {
            Some(a) => AddReviewNav::Toggle(*a),
            None => AddReviewNav::None,
        },
        Key::Enter => AddReviewNav::Confirm,
        _ => AddReviewNav::None,
    }
}

/// What one key does on the priority page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PriorityNav {
    None,
    Quit,
    /// Leave WITHOUT writing: the value is committed on Enter, so a
    /// half-typed number does not become the plan's priority.
    Cancel,
    /// Write `value` and go back.
    Commit(u16),
    /// The value as it now reads, after a nudge or a digit.
    Set(u16),
}

/// Priorities are 0–999, which is what `queue::set_priority` accepts.
pub(super) const PRIORITY_MAX: u16 = 999;

pub(super) fn priority_page_nav(value: u16, key: Key) -> PriorityNav {
    let step = |by: i32| PriorityNav::Set((value as i32 + by).clamp(0, PRIORITY_MAX as i32) as u16);
    match key {
        Key::Quit => PriorityNav::Quit,
        Key::Escape | Key::Focus | Key::Char(b'a') => PriorityNav::Cancel,
        Key::Enter => PriorityNav::Commit(value),
        Key::Left | Key::Minus => step(-10),
        Key::Right | Key::Plus => step(10),
        Key::PageUp => step(-100),
        Key::PageDown => step(100),
        Key::Up => step(1),
        Key::Down => step(-1),
        // Typed, digit by digit, which is why this is a page: a number
        // you can say outright beats one you have to walk to.
        Key::Char(c) if c.is_ascii_digit() => {
            let next = value as u32 * 10 + u32::from(c - b'0');
            PriorityNav::Set(next.min(PRIORITY_MAX as u32) as u16)
        }
        Key::Delete => PriorityNav::Set(value / 10),
        _ => PriorityNav::None,
    }
}

/// The page a remote row opens, if it opens one.
///
/// Named rather than inlined so the loop can ask which modes need
/// server administration data and get an answer that cannot drift from the rows: a page
/// opened from here without its data shows a blank credential and an
/// empty session list, which is what happened.
pub(super) fn remote_destination(a: &RemoteAction) -> Option<Mode> {
    match a {
        RemoteAction::Token => Some(Mode::TokenPage { scroll: 0 }),
        RemoteAction::Sessions => Some(Mode::SessionsPage { sel: 0 }),
        RemoteAction::Switch | RemoteAction::Open | RemoteAction::Phone => None,
    }
}

/// Whether this mode needs the cached host administration state.
pub(super) fn reads_server_admin(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::RemotePage { .. } | Mode::TokenPage { .. } | Mode::SessionsPage { .. }
    )
}

/// What one key does on the token page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TokenNav {
    None,
    Quit,
    Back,
    /// Mint a new credential. The old one stops working and every
    /// session it opened ends, which is why it is the destructive row.
    Rotate,
    /// A signed step. The LOOP clamps it against the extent the last
    /// render reported, the way the plan document does: a page that
    /// stored its own unbounded offset would let Down at the bottom
    /// pile up invisible overscroll that Up then has to spend.
    Scroll(i32),
}

pub(super) fn token_page_nav(key: Key) -> TokenNav {
    match key {
        Key::Quit => TokenNav::Quit,
        Key::Escape | Key::Focus | Key::Char(b'a') | Key::Left => TokenNav::Back,
        // Enter AND the row's own key: it is the only row, so there is
        // nothing to select and nothing to disambiguate.
        Key::Enter | Key::Char(b'x') => TokenNav::Rotate,
        // A credential plus its instructions can outgrow any pane, and
        // the exact characters are the whole point of the page.
        Key::Up => TokenNav::Scroll(-1),
        Key::Down => TokenNav::Scroll(1),
        Key::PageUp => TokenNav::Scroll(-10),
        Key::PageDown => TokenNav::Scroll(10),
        _ => TokenNav::None,
    }
}

/// What one key does on the sessions page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SessionsNav {
    None,
    Quit,
    Back,
    MoveCursor(usize),
    /// Backspace on a session. Enter does NOTHING here: a session must
    /// not be revocable by selecting it and pressing the key that
    /// means "go".
    Revoke(usize),
}

pub(super) fn sessions_page_nav(sel: usize, count: usize, key: Key) -> SessionsNav {
    match key {
        Key::Quit => SessionsNav::Quit,
        Key::Escape | Key::Focus | Key::Char(b'a') | Key::Left => SessionsNav::Back,
        Key::Up => SessionsNav::MoveCursor(move_selection(sel, count, false)),
        Key::Down => SessionsNav::MoveCursor(move_selection(sel, count, true)),
        Key::Delete if sel < count => SessionsNav::Revoke(sel),
        _ => SessionsNav::None,
    }
}

/// What the remote page shows, fetched from the running host.
#[derive(Debug, Clone)]
pub(super) struct RemotePage {
    /// This machine's token, as the row prints it for pasting.
    pub(super) token: String,
    pub(super) sessions: Vec<crate::cli::web::door::SessionRecord>,
    pub(super) admin_available: bool,
}

impl Default for RemotePage {
    fn default() -> Self {
        Self {
            token: String::new(),
            sessions: Vec::new(),
            admin_available: true,
        }
    }
}

pub(super) fn agent_detail_nav(sel: usize, actions: &[DetailAction], key: Key) -> DetailNav {
    let current = || actions.get(sel).copied().unwrap_or(DetailAction::Back);
    match key {
        Key::Quit => DetailNav::Quit,
        Key::Escape | Key::Focus | Key::Char(b'a') => DetailNav::Back,
        Key::Up => DetailNav::MoveCursor(move_selection(sel, actions.len(), false)),
        Key::Down => DetailNav::MoveCursor(move_selection(sel, actions.len(), true)),
        Key::Enter => DetailNav::Activate(current()),
        Key::Left | Key::Right | Key::Space if is_toggle(current()) => {
            DetailNav::Activate(current())
        }
        // A row's key fires that row, wherever the cursor is. The plan
        // and event pages always worked this way; this page did not,
        // which is why its rows showed no keys to fire
        // (one-menu-not-five).
        _ => match detail_hotkey(key, actions) {
            Some(a) => DetailNav::Activate(a),
            None => DetailNav::None,
        },
    }
}

/// What a keystroke means in a full-window document overlay (an
/// agent's facts, a failure, a link): dismiss it, scroll its body by a
/// signed line delta, copy it, or nothing. The overlay is READ-ONLY, so
/// (like a pager) `q`/Esc/Enter back out rather than quitting the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DocNav {
    None,
    Back,
    Scroll(i32),
    /// `y` — put the overlay's full text on the clipboard. A reason
    /// nobody can copy out is a reason that dies with the overlay.
    Copy,
}

/// Pure key routing for a document overlay. `page` is the viewport height
/// for PgUp/PgDn/Space. The loop clamps the resulting offset to the
/// content height.
pub(super) fn doc_nav(key: Key, page: usize) -> DocNav {
    let page = page as i32;
    match key {
        Key::Escape | Key::Enter | Key::Quit | Key::Focus | Key::Char(b'a') | Key::Left => {
            DocNav::Back
        }
        Key::Up => DocNav::Scroll(-1),
        Key::Down => DocNav::Scroll(1),
        Key::PageUp => DocNav::Scroll(-page),
        Key::Space | Key::PageDown => DocNav::Scroll(page),
        Key::Yes => DocNav::Copy,
        _ => DocNav::None,
    }
}

/// A pending roster mutation, by index (keeps [`Mode`] `Copy`).
/// Plan-page actions carry NO payload — the target stem is the loop's
/// `plan_page` (same Copy-preserving indirection as the indices).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfirmAction {
    /// Add the candidate at this index in the loop's picker list.
    AddCandidate {
        idx: usize,
        /// `ReviewKind` has no `Master` variant, so "add as master"
        /// is unrepresentable here rather than rejected downstream.
        /// Adding a master means demoting the incumbent, which is
        /// `clank agent make-master`'s job.
        tier: crate::cli::teams_config::ReviewKind,
    },
    /// Add the loop's `clone_page`, with this coverage.
    CloneAgent {
        tier: crate::cli::teams_config::ReviewKind,
    },
    /// Remove the agent at this index in `snapshot.agents`.
    RemoveAgent { idx: usize },
    /// Release the loop's [`ClearTarget`], captured in the keystroke
    /// that opened this confirm. `scroll` is the offset into its body,
    /// which a short pane cannot show whole.
    ClearSession { scroll: usize },
    /// `stash push` the open plan page's plan.
    StashPlan,
    /// Move the open (queued) plan page's item back to drafts.
    UnqueuePlan,
    /// `queue promote` the open (queued) plan page's item.
    PromotePlan,
    /// `queue add` the open draft page's draft.
    QueueDraft,
    /// Queue and promote the open draft page's draft.
    PromoteDraft,
    /// Ask the monitor to restart the open source page's command source.
    RestartSource,
    /// `stash pop` the open (stashed) plan page's plan.
    RestorePlan,
    /// `stash drop` the open (stashed) plan page's plan — the one
    /// action on this page with no way back, carrying the number of
    /// commits it destroys.
    ///
    /// On the variant rather than beside it, for the reason
    /// [`ConfirmAction::PurgeDrop`] records: a count that can go stale
    /// separately from the mode is a screen that promises one thing
    /// and does another.
    ///
    /// `identity` is WHICH stash, and it is the load-bearing half.
    /// The stem is a name, and a name can be popped and re-pushed over
    /// while this screen is open — so answering Yes on the count alone
    /// destroys whatever now answers to that name, which may not be
    /// what was shown and may even have the same count (codex on
    /// c1f9301).
    ///
    /// It carries the ref TARGET as well as the record's fingerprint,
    /// because either can go stale while the other holds: something
    /// can move the protective ref and leave the record alone, after
    /// which a fingerprint match says nothing about what is being
    /// deleted (codex on fe17dc4). Both travel to the delete, which
    /// refuses a mismatch rather than taking it.
    DropStashedPlan {
        commits: usize,
        identity: crate::cli::stash::StashIdentity,
    },
    /// `purge` (artifacts only) the open plan page's plan.
    PurgeArtifacts,
    /// `purge --drop` the open plan page's plan — the scariest one.
    /// Dropping a plan, carrying the number of commits it would take
    /// — the screen's own figure, computed when the screen opens.
    ///
    /// On the variant rather than beside it: the count and the mode
    /// must not be able to disagree, and a snapshot field read as
    /// `0` when a plan was FINISHED promised a drop of nothing and
    /// then dropped everything (codex on 3ed8a39).
    PurgeDrop { commits: usize },
    /// SIGTERM the open wait page's process. Carries no pid: the
    /// target is re-resolved from the page's identity AFTER the
    /// confirm, because everything checked before it is stale by the
    /// time the answer arrives.
    KillAttended,
}

impl ConfirmAction {
    /// Add defaults to Yes (non-destructive); everything else defaults
    /// to No — so Enter (which follows the default) never confirms a
    /// removal, stash, or purge.
    pub(super) fn default_yes(self) -> bool {
        matches!(
            self,
            ConfirmAction::AddCandidate { .. } | ConfirmAction::CloneAgent { .. }
        )
    }
    /// True for confirms that came FROM the plan page. Rendering is
    /// page-shaped for every confirm; this is only for navigation and
    /// execution routing.
    pub(super) fn is_plan_page(self) -> bool {
        matches!(
            self,
            ConfirmAction::StashPlan
                | ConfirmAction::UnqueuePlan
                | ConfirmAction::PromotePlan
                | ConfirmAction::QueueDraft
                | ConfirmAction::PromoteDraft
                | ConfirmAction::RestorePlan
                | ConfirmAction::DropStashedPlan { .. }
                | ConfirmAction::PurgeArtifacts
                | ConfirmAction::PurgeDrop { .. }
        )
    }
}

impl Mode {
    /// True for every agent-region sub-state (panel, picker, confirm) —
    /// the log is the only non-agents mode. Drives the focus rail/header.
    pub(super) fn agents_focused(self) -> bool {
        !matches!(self, Mode::LogScroll)
    }
    pub(super) fn log_focused(self) -> bool {
        matches!(self, Mode::LogScroll)
    }
    /// The panel has focus, and the log under it sits at its top. Every
    /// other mode is the log or a page over it, which keeps its place.
    pub(super) fn panel_tops_log(self) -> bool {
        matches!(self, Mode::AgentPanel { .. })
    }
    /// The agent-panel cursor row, else `None` (picker/confirm/log have
    /// no agent-row cursor).
    pub(super) fn selected(self) -> Option<usize> {
        match self {
            Mode::AgentPanel { sel } => Some(sel),
            _ => None,
        }
    }

    /// The Tab/focus-key transition: from the log, enter the panel at row
    /// 0 (only if there's a roster to enter); from any agent-region mode,
    /// return to the log. The single focus-toggle rule, shared by every
    /// handler arm.
    pub(super) fn toggle_focus(self, agents_len: usize) -> Mode {
        match self {
            Mode::LogScroll if agents_len > 0 => Mode::AgentPanel { sel: 0 },
            // The plan page isn't part of the log↔agents focus cycle;
            // Tab is a no-op there (esc leaves the page).
            m @ (Mode::PlanDetail { .. } | Mode::PurgeChoice { .. }) => m,
            _ => Mode::LogScroll,
        }
    }
}

/// The open WAIT page's identity, held beside the `Copy` [`Mode`].
///
/// The ATTENDANCE INSTANCE, not just the agent and task: the same
/// agent can attend the same task again, and a replacement record
/// carries a new pid, description and `at`. Keying on label+task alone
/// would leave this page — or a confirm standing on top of it —
/// pointed at a different wait than the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WaitPage {
    pub(super) label: String,
    pub(super) task: String,
    /// Per-record, so a replacement is a DIFFERENT instance.
    pub(super) at: String,
    pub(super) pid: Option<i32>,
    pub(super) token: Option<crate::proc_identity::ProcToken>,
}

impl WaitPage {
    pub(super) fn new(label: &str, att: &crate::cli::agent_state::Attended) -> Self {
        Self {
            label: label.to_string(),
            task: att.task.clone(),
            at: att.at.clone(),
            pid: att.pid,
            token: att.token.clone(),
        }
    }

    /// Is this still the same attendance? Compared in full — agent,
    /// task, instance, PID and full recorded birth token.
    pub(super) fn matches(&self, label: &str, att: &crate::cli::agent_state::Attended) -> bool {
        self.label == label
            && self.task == att.task
            && self.at == att.at
            && self.pid == att.pid
            && self.token == att.token
    }
}

/// The open EVENT page (tui-github-event-page): the target copy key,
/// the retained component member-key set (the retarget lookup — the
/// fresh snapshot cannot reconstruct membership from one key), and
/// the freshly-derived merged event. Set/cleared with
/// [`Mode::EventDetail`].
#[derive(Debug, Clone)]
pub(super) struct EventPage {
    /// A full inbox copy key or an outgoing operation identity. Only inbox
    /// members are acknowledgement targets; outgoing identities only navigate.
    pub(super) target: crate::cli::github::timeline::EventKey,
    /// The component's inbox and outgoing keys as of the last successful
    /// refresh; retargeting follows the first surviving key.
    pub(super) retained: Vec<crate::cli::github::timeline::EventKey>,
    /// The component's current merged view.
    pub(super) event: crate::cli::github::timeline::MergedEvent,
    /// Standing watch prompts, deduplicated: `None` attribution when
    /// every member's prompt agrees, per-agent attribution when they
    /// differ (tui-github-event-page).
    pub(super) prompts: Vec<(Option<String>, String)>,
    /// Scroll offset into the details body (facts/members/prompts) —
    /// the plan page's document-scroll model, so long multiline
    /// prompts are always reachable.
    pub(super) scroll: usize,
    /// The GitHub body request, when this event names an object to
    /// read (tui-github-event-content). `None` for legacy rows and
    /// pushes, which name none.
    pub(super) content: Option<super::event_content::ContentSlot>,
}

/// One row of the event page's action menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EventAction {
    /// Open the event URL via the platform opener.
    OpenBrowser,
    /// Open the pull request or issue the event belongs to.
    ///
    /// Its OWN action rather than a fallback inside `OpenBrowser`,
    /// because the two coexist: the event URL is anchored at the
    /// comment or review, and a reader who wants the thread around it
    /// wants a different address. One row resolving a single URL had
    /// to drop one of them, and dropped the thread exactly when the
    /// fetch succeeded.
    ///
    /// It is also what remains when the object is GONE: a deleted
    /// review comment still belongs to a PR, so a row that can no
    /// longer be fetched is not a dead end.
    OpenContainer,
    /// Ack every unhandled copy (the fanout through the shared core).
    Ack,
    /// Re-request the GitHub body. Offered ONLY while the content is
    /// in a retryable failure, so it never becomes a key that sits
    /// there doing nothing (tui-github-event-content, Contract 4).
    Retry,
    /// Close the page.
    Back,
}

/// An event action's key and the label the page shows for it —
/// defined together, in one arm per action, so the two cannot drift.
/// The render draws `.1`; [`event_hotkey`] matches `.0`. Adding an
/// action with a key that looks live and does nothing now requires
/// going out of your way (tui-event-page-hotkeys).
pub(super) fn event_action_key(a: EventAction) -> (Key, &'static str) {
    match a {
        EventAction::OpenBrowser => (Key::Html, "o"),
        EventAction::OpenContainer => (Key::Char(b'c'), "c"),
        // The physical letter, NOT `Key::Focus`: that variant is Tab
        // too, and acking every copy is destructive.
        EventAction::Ack => (Key::Char(b'a'), "a"),
        EventAction::Retry => (Key::Char(b'r'), "r"),
        EventAction::Back => (Key::Escape, "esc"),
    }
}

/// Resolve a keypress to an event-page action, gated on the action
/// being OFFERED right now — mirroring `plan_hotkey`. A no-URL event
/// has no browser row, so `o` is inert there rather than launching
/// nothing; a fully-handled event has no ack row, so `a` cannot
/// re-ack it.
pub(super) fn event_hotkey(key: Key, actions: &[EventAction]) -> Option<EventAction> {
    actions
        .iter()
        .copied()
        .find(|a| event_action_key(*a).0 == key)
}

/// The event page's actions in display order: unavailable actions are
/// OMITTED (no URL → no browser row; fully handled → no ack row),
/// matching how the other pages degrade.
pub(super) fn event_actions(
    has_url: bool,
    has_container: bool,
    unhandled: bool,
    retryable: bool,
) -> Vec<EventAction> {
    let mut out = Vec::new();
    if has_url {
        out.push(EventAction::OpenBrowser);
    }
    if has_container {
        out.push(EventAction::OpenContainer);
    }
    if unhandled {
        out.push(EventAction::Ack);
    }
    if retryable {
        out.push(EventAction::Retry);
    }
    out.push(EventAction::Back);
    out
}

/// The actions a page currently offers, read off the page itself so
/// availability and the page's real state cannot disagree.
pub(super) fn actions_for(ep: &EventPage) -> Vec<EventAction> {
    event_actions(
        event_open_url(ep).is_some(),
        event_container_url(&ep.event).is_some(),
        ep.event.unhandled,
        ep.content.as_ref().is_some_and(|c| c.state.is_retryable()),
    )
}

/// Keep the cursor on the SAME action across an availability change.
///
/// Selection is an INDEX, but the action list changes asynchronously:
/// a failed fetch inserts Retry ABOVE Back, so the index that meant
/// "close the page" silently comes to mean "retry". Rebinding by
/// identity is what stops a completion landing under the operator's
/// cursor from repurposing the key they were about to press.
///
/// If the selected action is gone entirely, fall back to the LAST
/// entry — always Back, and the only action that cannot do anything
/// the operator did not ask for.
pub(super) fn rebind_event_sel(before: &[EventAction], sel: usize, after: &[EventAction]) -> usize {
    let last = after.len().saturating_sub(1);
    match before.get(sel) {
        Some(want) => after.iter().position(|a| a == want).unwrap_or(last),
        None => last,
    }
}

/// Carry the detail-page cursor across a change in its action list —
/// the reopen row appearing or leaving as session discovery changes — by the
/// ACTION under it, not its index. Clamping the index alone repurposes
/// the key: a reviewer page with reopen selected at 6 whose pane comes
/// back has `remove` at 6 (codex on e310988). A vanished action falls
/// back to the last row, always Back, the one action that cannot do
/// anything the operator did not ask for.
pub(super) fn rebind_detail_sel(
    before: &[DetailAction],
    sel: usize,
    after: &[DetailAction],
) -> usize {
    let last = after.len().saturating_sub(1);
    match before.get(sel) {
        Some(want) => after.iter().position(|a| a == want).unwrap_or(last),
        None => last,
    }
}

/// Before a frame paints an agent's page: session discovery may have changed
/// the action list since the last painted one, so carry the cursor
/// across by its action and record what THIS frame will show. Off the
/// page nothing is shown. Pure, so the frame sequence a worker wake
/// produces — no key in between — is testable (codex on 44e937e).
///
/// `shown` is `None` when no page was painted last frame — entering
/// the page from the panel — and then the requested cursor stands
/// (clamped): there is no earlier list whose action it could mean, and
/// rebinding from nothing sent every first entry to Back (codex on
/// 18b70d3).
pub(super) fn settle_detail_cursor(
    mode: Mode,
    agents: &[crate::cli::status::AgentAutoRow],
    session_found: bool,
    shown: &mut Option<Vec<DetailAction>>,
) -> Mode {
    let Mode::AgentDetail { idx, sel } = mode else {
        *shown = None;
        return mode;
    };
    let Some(agent) = agents.get(idx) else {
        *shown = None;
        return mode;
    };
    let now = detail_actions(agent.role, session_found, agent.clearable());
    let sel = match shown {
        Some(last) if *last != now => rebind_detail_sel(last, sel, &now),
        Some(_) => sel,
        None => sel.min(now.len().saturating_sub(1)),
    };
    *shown = Some(now);
    Mode::AgentDetail { idx, sel }
}

/// What the open agent page knows about the session its agent is bound
/// to: which session — the bound session's own tool and id — and
/// whether that tool still has it. Lives in the loop beside `mode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SeenSession {
    pub(super) tool: clank_core::vocab::Tool,
    pub(super) id: String,
    /// The probe's answer; `None` when the tool's store cannot be
    /// probed, which is never shown as gone.
    pub(super) present: Option<bool>,
}

impl SeenSession {
    pub(super) fn is_of(&self, session: &clank_core::Session) -> bool {
        self.tool == session.tool && self.id == session.id.as_str()
    }
}

/// What the clear confirm will discard: an agent's binding and pending
/// fork as they stood when the confirm opened, at least one of them
/// present.
///
/// Captured from the roster row in the SAME keystroke that opens the
/// confirm, never from a painted frame: keys arrive in batches, and a
/// batch that opens a page and presses `u` — or leaves one agent's page
/// for another's — acts before any frame shows what it acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ClearTarget {
    pub(super) label: String,
    pub(super) session: Option<clank_core::Session>,
    pub(super) fork: Option<crate::cli::fork::PendingFork>,
}

impl ClearTarget {
    pub(super) fn of(agent: &crate::cli::status::AgentAutoRow) -> Option<Self> {
        agent.clearable().then(|| Self {
            label: agent.label.clone(),
            session: agent.session.clone(),
            fork: agent.pending_fork.clone(),
        })
    }
}

/// Open the clear confirm on `agent`: the confirm and what it will
/// discard, taken together, or `None` when it has nothing to discard.
pub(super) fn open_clear_confirm(
    agent: &crate::cli::status::AgentAutoRow,
) -> Option<(Mode, ClearTarget)> {
    let target = ClearTarget::of(agent)?;
    let confirm = Mode::Confirm {
        action: ConfirmAction::ClearSession { scroll: 0 },
    };
    Some((confirm, target))
}

/// The clear confirm's body offset after `key`, or `None` when the key
/// does not scroll. `max` is the last offset the body has at the pane's
/// current size; an offset left past it by a pane that grew steps from
/// `max`, not from where it was.
pub(super) fn clear_confirm_scroll(scroll: usize, key: Key, max: usize) -> Option<usize> {
    let scroll = scroll.min(max);
    match key {
        Key::Up => Some(scroll.saturating_sub(1)),
        Key::Down => Some((scroll + 1).min(max)),
        Key::Top => Some(0),
        Key::Bottom => Some(max),
        _ => None,
    }
}

/// Settle the agent page's [`SeenSession`] before a frame.
///
/// The probe walks the tool's session store — for codex, every rollout
/// file when the id is missing — and the snapshot is rebuilt on every
/// repo change, so it is asked here, once for each session the open
/// page shows, and never by the snapshot. A different session bound
/// under the page is asked about afresh rather than inheriting the old
/// answer. It exists only while an agent page is open, so opening the
/// page again asks again.
pub(super) fn settle_seen_session(
    mode: Mode,
    agents: &[crate::cli::status::AgentAutoRow],
    seen: &mut Option<SeenSession>,
    probe: impl FnOnce(clank_core::vocab::Tool, &str) -> Option<bool>,
) {
    match mode {
        Mode::AgentDetail { idx, .. } => match agents.get(idx).and_then(|a| a.session.as_ref()) {
            None => *seen = None,
            Some(bound) if seen.as_ref().is_some_and(|s| s.is_of(bound)) => {}
            Some(bound) => {
                *seen = Some(SeenSession {
                    tool: bound.tool,
                    id: bound.id.as_str().to_string(),
                    present: probe(bound.tool, bound.id.as_str()),
                })
            }
        },
        _ => *seen = None,
    }
}

/// Whether `label` has a live pane, given the worker's last report.
pub(super) fn presence_in(
    presence: &Option<std::collections::BTreeSet<String>>,
    label: &str,
) -> Presence {
    match presence {
        None => Presence::Unknown,
        Some(live) if live.contains(label) => Presence::Live,
        Some(_) => Presence::Missing,
    }
}

/// The browser address of the pull request or issue this event
/// belongs to, or `None` when the event does not name one.
///
/// Derived from the KIND, never guessed from the number: a number
/// alone cannot say whether `/pull/` or `/issues/` is the right path,
/// and GitHub redirecting one to the other is not a reason to record
/// the wrong one. A kind that is not one of these families — a branch
/// push, a command source's event — names no container at all.
///
/// Derived at RENDER time on purpose. Every row already written
/// carries no container URL, and the event log is append-only, so
/// deriving is what makes those rows openable too.
pub(super) fn event_container_url(
    ev: &crate::cli::github::timeline::MergedEvent,
) -> Option<String> {
    use crate::cli::github::timeline::Backend;
    if ev.backend != Backend::Github {
        return None;
    }
    let number = ev.number?;
    let path = match ev.kind.as_str() {
        "pr_opened" | "pr_updated" | "pr_merged" | "pr_comment" | "ci_passed" | "ci_failed" => {
            "pull"
        }
        "issue_opened" | "issue_closed" | "issue_comment" => "issues",
        _ => return None,
    };
    Some(format!("https://github.com/{}/{path}/{number}", ev.source))
}

/// The URL the browser action opens: the FETCHED object's own link
/// when we have it — for a comment that is the anchored permalink —
/// else whatever the event record carried.
pub(super) fn event_open_url(ep: &EventPage) -> Option<String> {
    if let Some(slot) = &ep.content
        && let super::event_content::ContentState::Ready(b) = &slot.state
        && let Some(u) = &b.url
    {
        return Some(u.clone());
    }
    ep.event.url.clone()
}

/// The EXECUTED effect of an event-page action — the tested seam
/// codex 525cef1 asked for: the URL extraction and the fanout list
/// are resolved HERE (pure, recorded in tests with the exact URL);
/// the loop only routes `Open` to the shared platform opener and
/// `AckFanout` to the shared ack core.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum EventEffect {
    /// Launch this exact URL via the shared opener.
    Open(String),
    /// Fan these member keys through the shared events-ack core.
    AckFanout(Vec<crate::cli::github::timeline::MemberKey>),
    /// Close the page.
    Close,
    /// Re-request the body under a fresh generation.
    RetryContent,
    /// Nothing to do (e.g. OpenBrowser with no URL — the menu omits
    /// it, this is the belt).
    None,
}

pub(super) fn event_action_effect(ep: &EventPage, a: EventAction) -> EventEffect {
    match a {
        EventAction::OpenContainer => event_container_url(&ep.event)
            .map(EventEffect::Open)
            .unwrap_or(EventEffect::None),
        EventAction::OpenBrowser => event_open_url(ep)
            .map(EventEffect::Open)
            .unwrap_or(EventEffect::None),
        EventAction::Ack => EventEffect::AckFanout(
            ep.event
                .members
                .iter()
                .filter(|m| !m.acked)
                .map(|m| m.key.clone())
                .collect(),
        ),
        EventAction::Retry => EventEffect::RetryContent,
        EventAction::Back => EventEffect::Close,
    }
}

/// Event-page navigation outcome — pure key routing, IO stays in
/// the loop (same shape as [`PlanNav`]).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum EventNav {
    Sel(usize),
    /// Scroll the details body (the plan page's continuous
    /// buttons→document model).
    Scroll(i32),
    Back,
    Act(EventAction),
    None,
}

pub(super) fn event_detail_nav(
    sel: usize,
    actions: &[EventAction],
    k: Key,
    page: usize,
    scroll: usize,
) -> EventNav {
    let page = page as i32;
    let last = actions.len().saturating_sub(1);
    match k {
        // Esc AND q return to the log (the page never quits the TUI —
        // tui-github-event-page).
        Key::Escape | Key::Quit => EventNav::Back,
        Key::Up if sel == last && scroll > 0 => EventNav::Scroll(-1),
        Key::Up => EventNav::Sel(sel.saturating_sub(1)),
        Key::Down if sel == last => EventNav::Scroll(1),
        Key::Down => EventNav::Sel((sel + 1).min(last)),
        Key::PageUp => EventNav::Scroll(-page),
        Key::Space | Key::PageDown => EventNav::Scroll(page),
        Key::Enter => actions
            .get(sel)
            .map_or(EventNav::None, |a| EventNav::Act(*a)),
        _ => EventNav::None,
    }
}

/// The commit a commit page shows: the commit and every reviewer's
/// verdict and full feedback body. Anchored by `sha`, so a refresh
/// re-reads the SAME commit.
pub(super) struct CommitDetail {
    pub(super) sha: crate::lifecycle::CommitSha,
    pub(super) short: String,
    pub(super) subject: String,
    pub(super) body: String,
    /// `(author, verdict, full feedback body)` per reviewer.
    pub(super) reviews: Vec<(String, clank_core::vocab::Verdict, String)>,
    /// Per-file +/− counts vs first parent (display; empty when the
    /// numstat read fails — the page still opens).
    pub(super) stats: Vec<crate::git_io::FileStat>,
}

/// The open commit page (every-object-in-the-tui-has-a-page).
pub(super) struct CommitPage {
    pub(super) detail: CommitDetail,
    /// The subject's one plan tag, when that plan has a readable page.
    /// This is the commit's own attribution, not its log umbrella.
    pub(super) plan: Option<crate::lifecycle::PlanKey>,
    /// Scroll offset into the document beneath the rows.
    pub(super) scroll: usize,
    /// With the document focused, the file row the cursor is on, by its
    /// path; `None` is the prose. A path, never a row number, so the
    /// cursor stays on its file when a refresh reshapes the list.
    pub(super) file: Option<String>,
    /// What the last open said, shown in place of the key hint until
    /// the next key.
    pub(super) said: Option<String>,
    /// The row a plan page was opened from, as indexed in the rows the
    /// page had then: where that page's Back returns.
    pub(super) left_at: usize,
}

impl CommitPage {
    /// [`Self::file`] when it still names one of the commit's files.
    pub(super) fn file(&self) -> Option<&str> {
        let file = self.file.as_deref()?;
        self.detail
            .stats
            .iter()
            .any(|s| s.path == file)
            .then_some(file)
    }
}

/// One row of the commit page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CommitAction {
    OpenHtml,
    /// Open the page of a plan the commit's tag names.
    OpenPlan(crate::lifecycle::PlanKey),
    Back,
}

pub(super) fn commit_actions(plan: &Option<crate::lifecycle::PlanKey>) -> Vec<CommitAction> {
    let mut actions = vec![CommitAction::OpenHtml];
    if let Some(plan) = plan {
        actions.push(CommitAction::OpenPlan(plan.clone()));
    }
    actions.push(CommitAction::Back);
    actions
}

/// The one plan row keeps the existing `1` shortcut.
pub(super) fn commit_action_key(actions: &[CommitAction], i: usize) -> Option<(Key, &'static str)> {
    match actions.get(i)? {
        CommitAction::OpenHtml => Some((Key::Html, "o")),
        CommitAction::Back => Some((Key::Escape, "esc")),
        CommitAction::OpenPlan(_) => Some((Key::Char(b'1'), "1")),
    }
}

/// One keypress on the commit page → what the loop should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CommitNav {
    /// Put the cursor on row `x` (or the document's prose), off any file.
    Sel(usize),
    /// Scroll the document. A scroll is a move in the prose, so it
    /// leaves any file row.
    Scroll(i32),
    /// Focus the document on this file's row.
    File(String),
    /// Leave the file rows for the prose beneath them.
    Prose,
    Open(String),
    Act(CommitAction),
    None,
}

/// The document's focus walks the file rows before the prose: ↓ from
/// the last button lands on the first file, ↓ past the last file
/// enters the prose, which scrolls; ↑ comes back the same way. PgUp,
/// PgDn and Space always scroll.
pub(super) fn commit_page_nav(
    sel: usize,
    actions: &[CommitAction],
    files: &[crate::git_io::FileStat],
    file: Option<&str>,
    key: Key,
    page: usize,
    scroll: usize,
) -> CommitNav {
    if let Some(i) =
        (0..actions.len()).find(|&i| commit_action_key(actions, i).is_some_and(|(k, _)| k == key))
    {
        return CommitNav::Act(actions[i].clone());
    }
    let doc = document_focus(actions);
    let to_file = |i: usize| CommitNav::File(files[i].path.clone());
    let at = file
        .filter(|_| sel == doc)
        .and_then(|f| files.iter().position(|s| s.path == f));
    match (key, at) {
        (Key::Down, None) if sel + 1 == doc && !files.is_empty() => return to_file(0),
        (Key::Up, None) if sel == doc && scroll == 0 && !files.is_empty() => {
            return to_file(files.len() - 1);
        }
        (Key::Up, Some(0)) => return CommitNav::Sel(doc - 1),
        (Key::Up, Some(i)) => return to_file(i - 1),
        (Key::Down, Some(i)) if i + 1 == files.len() => return CommitNav::Prose,
        (Key::Down, Some(i)) => return to_file(i + 1),
        (Key::Enter, Some(i)) => return CommitNav::Open(files[i].path.clone()),
        _ => {}
    }
    match page_move(sel, doc, key, page, scroll) {
        Some(PageMove::Sel(x)) => CommitNav::Sel(x),
        Some(PageMove::Scroll(d)) => CommitNav::Scroll(d),
        None if key == Key::Enter => actions
            .get(sel)
            .cloned()
            .map_or(CommitNav::None, CommitNav::Act),
        // `q` backed out of the commit view this page replaced; quitting
        // the TUI on it now would punish the habit.
        None if key == Key::Quit => CommitNav::Act(CommitAction::Back),
        None => CommitNav::None,
    }
}

/// The open plan page's identity + derived facts (tui-plan-actions-page).
/// Lives in the loop beside `mode` (which stays `Copy`); set and cleared
/// together with `Mode::PlanDetail`/`PurgeChoice`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PlanPage {
    pub(super) stem: String,
    pub(super) st: PlanPageState,
    /// A queued page's entry, by FILE — see [`resolve_queued`]. `None`
    /// on an active/finished page. Replaced by what `set_priority`
    /// returns after a rename from the page.
    pub(super) entry: Option<std::path::PathBuf>,
    /// The plan document's markdown, read once when the page opens
    /// (and on refresh) — rendered beneath the buttons. `None` when the
    /// file is unreadable.
    pub(super) body: Option<String>,
    /// Scroll offset into the rendered document body.
    pub(super) scroll: usize,
    /// The drafts list row it was opened from, which its Back returns
    /// to; `None` when it was opened from anywhere else.
    pub(super) drafts_row: Option<usize>,
}

/// The interactive state `render_at` needs beyond the snapshot: which
/// mode owns the keyboard and the freshly-read add-picker candidates.
/// Bundled so the render signature stays small (and future interactive
/// bits land here, not as more args).
pub(super) struct PanelView<'a> {
    pub(super) mode: Mode,
    pub(super) plan_page: Option<&'a PlanPage>,
    /// The source a source page shows.
    pub(super) source_page: Option<&'a SourceRef>,
    /// The source row whose agents `Mode::SourceMembers` lists.
    pub(super) source_group: Option<&'a GroupRef>,
    pub(super) commit_page: Option<&'a CommitPage>,
    pub(super) event_page: Option<&'a EventPage>,
    pub(super) wait_page: Option<&'a WaitPage>,
    pub(super) wait_process: Option<&'a super::wait_process::Slot>,
    pub(super) wait_scroll: usize,
    pub(super) seen_session: Option<&'a SeenSession>,
    pub(super) clear_target: Option<&'a ClearTarget>,
    pub(super) plan_input: Option<&'a TextInput>,
    pub(super) clone_page: Option<&'a ClonePage>,
    pub(super) block_page: Option<&'a super::block_page::BlockPage>,
    pub(super) picker: &'a [crate::cli::status::AvailableAgent],
    /// The selected log ENTRY (index into the scroll sequence) — drawn
    /// with the unified selection band when the log is focused.
    pub(super) log_cursor: usize,
    /// Whole-pane pressure offset (tui-short-pane-whole-scroll): how
    /// many SCROLLABLE header rows (gauges, agents/stash/queue
    /// sections — never the bar) are scrolled off the top to give a
    /// focused log its minimum viewport in a short pane. 0 = today's
    /// rendering, byte for byte.
    pub(super) lift: usize,
    /// Whether zellij answers, as the reconcile worker last saw it.
    pub(super) reach: crate::cli::status_tui::zellij::ZellijReach,
    /// A session was found even if its pane listing failed; `None` until
    /// the worker has said.
    pub(super) session_found: Option<bool>,
    /// The remote switch, drawn beside the zellij glyph and as a row
    /// under the agents; `remote_detail` is what the row says beside
    /// its state — the URL when on, the reason when failed.
    pub(super) remote: crate::cli::status_tui::remote::Shown,
    pub(super) remote_detail: Option<&'a str>,
    /// The remote page's lists, read when that page is the mode.
    pub(super) remote_page: Option<&'a RemotePage>,
    /// This repo's labels with a live pane, as the worker last listed
    /// them; `None` until a listing answers, or outside zellij.
    pub(super) presence: Option<std::collections::BTreeSet<String>>,
    /// Bound sessions whose process is still running after their pane
    /// disappeared. Read-only worker observation for the agent mark.
    pub(super) lost: std::collections::BTreeSet<String>,
    /// This TUI runs a build that is no longer the installed one, and
    /// has not restarted itself.
    pub(super) stale_build: bool,
}

impl<'a> PanelView<'a> {
    pub(super) fn presence_of(&self, label: &str) -> Presence {
        presence_in(&self.presence, label)
    }

    /// A view with just a mode (no picker, cursor at 0) — the common
    /// case for tests and the log-scroll default.
    #[cfg(test)]
    pub(super) fn just(mode: Mode) -> Self {
        Self {
            mode,
            plan_page: None,
            source_page: None,
            source_group: None,
            commit_page: None,
            event_page: None,
            wait_page: None,
            wait_process: None,
            wait_scroll: 0,
            seen_session: None,
            clear_target: None,
            plan_input: None,
            clone_page: None,
            block_page: None,
            picker: &[],
            log_cursor: 0,
            lift: 0,
            reach: crate::cli::status_tui::zellij::ZellijReach::NotInSession,
            session_found: Some(false),
            remote: Default::default(),
            remote_detail: None,
            remote_page: None,
            presence: None,
            lost: Default::default(),
            stale_build: false,
        }
    }
}

/// What an `AgentPanel` keystroke means — PURE routing over the cursor
/// position and the selected row's role, so every case is unit-tested
/// and the loop only executes the result (the sole place IO happens).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PanelAction {
    None,
    Quit,
    /// Tab/Esc — hand focus back to the log.
    LeaveFocus,
    /// Move the cursor to this row.
    MoveCursor(usize),
    /// `Down` past the last panel row ("+ add") — cross into the log.
    EnterLog,
    /// Toggle auto on the agent at this index (SPC, quick path).
    ToggleAuto(usize),
    /// Open the per-agent detail page (Enter on an agent row).
    OpenDetail(usize),
    /// Open the wait attended by that agent.
    OpenWait(usize),
    /// Open the add picker (Enter/Space on the "+ add" row).
    OpenPicker,
    /// The remote switch (Space on the remote row).
    ToggleRemote,
    /// Open the remote page (Enter on the remote row).
    OpenRemotePage,
    /// Open the remote's URL in the browser again (`o` on its row).
    OpenRemote,
    /// Open a queued plan's page (Enter on a queue row) — the plan page
    /// in its queued state; every other queue action lives there.
    OpenQueueItem(usize),
    /// Open a stashed plan's read overlay (Enter on a STASH row) — the
    /// body comes from the record's protective ref.
    OpenStashItem(usize),
    /// Open a stashed plan's HTML page in the browser (`o` on a STASH row).
    OpenStashHtml(usize),
    /// Open the drafts list (Enter on the drafts row).
    OpenDrafts,
    /// Open an event source's page (Enter on its row).
    OpenSource(usize),
    OpenTimers,
}

/// Pure key routing for the agent panel. `agents` is the roster; the
/// "+ add" row sits at index `agents.len()`; `queue_len` QUEUE rows
/// follow at `agents.len()+1..` (Enter reads the queued plan, `o` opens
/// its HTML page, +/- nudge its priority). Removal/role/tier are no
/// longer panel actions — Enter opens the detail page where they live.
/// One CURSOR POSITION in the agent panel, knowing what it is.
///
/// The panel used to derive this arithmetically — `agents.len()` was
/// the add button, stash rows were `sel - add_row - 1`, and so on —
/// which works only while drawn rows and cursor positions correspond
/// one to one. They no longer do: an attending agent draws a wait line
/// beneath it. Positions are enumerated now, so a new row kind cannot
/// silently shift the arithmetic under every other segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PanelRow {
    Agent(usize),
    /// The wait attended by that agent, drawn beneath its row.
    Wait(usize),
    Add,
    /// The remote switch, under the agent list: its state and URL.
    Remote,
    Stash(usize),
    Queue(usize),
    /// `drafts: N`, under the queue, when there are any.
    Drafts,
    /// A configured event source, in the region above the log.
    Source(usize),
    /// `⏰ timers`, under the sources, while any timer is active.
    Timers,
}

/// Every cursor position in the panel, in screen order. `waits` holds
/// the agent indices whose wait is BOTH live and drawable — a row the
/// cursor can reach must be a row the user can see.
pub(super) fn panel_rows(
    agents_len: usize,
    waits: &[usize],
    stash_len: usize,
    queue_len: usize,
    drafts: bool,
    sources_len: usize,
    timers: bool,
) -> Vec<PanelRow> {
    let mut out =
        Vec::with_capacity(agents_len + waits.len() + 3 + stash_len + queue_len + sources_len);
    for i in 0..agents_len {
        out.push(PanelRow::Agent(i));
        if waits.contains(&i) {
            out.push(PanelRow::Wait(i));
        }
    }
    out.push(PanelRow::Add);
    out.push(PanelRow::Remote);
    out.extend((0..stash_len).map(PanelRow::Stash));
    out.extend((0..queue_len).map(PanelRow::Queue));
    if drafts {
        out.push(PanelRow::Drafts);
    }
    out.extend((0..sources_len).map(PanelRow::Source));
    if timers {
        out.push(PanelRow::Timers);
    }
    out
}

/// The cursor position of the "+ add" row — the fallback every action
/// that leaves a picker or removes an agent returns to.
pub(super) fn add_row_index(rows: &[PanelRow]) -> usize {
    rows.iter()
        .position(|r| matches!(r, PanelRow::Add))
        .unwrap_or(0)
}

pub(super) fn agent_panel_action(sel: usize, rows: &[PanelRow], key: Key) -> PanelAction {
    let total = rows.len();
    let here = rows.get(sel).copied();
    let on_add = matches!(here, Some(PanelRow::Add));
    let stash_idx = match here {
        Some(PanelRow::Stash(i)) => Some(i),
        _ => None,
    };
    let on_last = sel + 1 == total;
    match key {
        Key::Quit => PanelAction::Quit,
        Key::Focus | Key::Char(b'a') | Key::Escape => PanelAction::LeaveFocus,
        Key::Up => PanelAction::MoveCursor(move_selection(sel, total, false)),
        // `Down` past the bottom row flows into the log — continuous
        // navigation across the panel↔log boundary.
        Key::Down if on_last => PanelAction::EnterLog,
        Key::Down => PanelAction::MoveCursor(move_selection(sel, total, true)),
        // Enter activates the row: the picker on "+ add", the plan page
        // on a queue row, the detail page on an agent. Space is the quick
        // inline auto-toggle (or the picker on "+ add"); it does nothing
        // on a queue row (no accidental page).
        Key::Enter if on_add => PanelAction::OpenPicker,
        Key::Enter => match here {
            Some(PanelRow::Stash(i)) => PanelAction::OpenStashItem(i),
            Some(PanelRow::Queue(q)) => PanelAction::OpenQueueItem(q),
            Some(PanelRow::Drafts) => PanelAction::OpenDrafts,
            Some(PanelRow::Source(i)) => PanelAction::OpenSource(i),
            Some(PanelRow::Timers) => PanelAction::OpenTimers,
            Some(PanelRow::Agent(i)) => PanelAction::OpenDetail(i),
            Some(PanelRow::Wait(i)) => PanelAction::OpenWait(i),
            Some(PanelRow::Remote) => PanelAction::OpenRemotePage,
            _ => PanelAction::None,
        },
        // A queue row answers Enter and nothing else: its actions —
        // open, priority, unqueue, promote — are on its page, where
        // they are visible (a-queued-plan-has-a-page).
        Key::Html if matches!(here, Some(PanelRow::Remote)) => PanelAction::OpenRemote,
        Key::Html => match stash_idx {
            Some(i) => PanelAction::OpenStashHtml(i),
            None => PanelAction::None,
        },
        Key::Space if on_add => PanelAction::OpenPicker,
        Key::Space if matches!(here, Some(PanelRow::Remote)) => PanelAction::ToggleRemote,
        // Space is the agent's inline auto-toggle and belongs to no
        // other row kind — a wait has no auto mode to flip.
        Key::Space => match here {
            Some(PanelRow::Agent(i)) => PanelAction::ToggleAuto(i),
            _ => PanelAction::None,
        },
        _ => PanelAction::None,
    }
}

/// Resolve a Confirm keystroke: `Some(true)` confirm, `Some(false)`
/// cancel, `None` ignore. In a confirm `q` CANCELS (it does not quit
/// the TUI), and Enter follows the action's default — so a destructive
/// default is never confirmed by Enter.
pub(super) fn confirm_decision(action: ConfirmAction, key: Key) -> Option<bool> {
    match key {
        Key::Yes => Some(true),
        Key::No | Key::Escape | Key::Quit => Some(false),
        Key::Enter => Some(action.default_yes()),
        _ => None,
    }
}

/// Parse a burst of stdin bytes into scroll keys — arrow keys,
/// PgUp/PgDn, plus vi-ish `j`/`k`/`g`/`G`, space (page down), `q` (quit).
/// One keystroke for a TEXT INPUT: printable bytes are literal text
/// (vi keys, y/n/o/q — everything — because "block reason" needs to
/// contain the letter j). Only the structural keys keep meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextKey {
    Char(u8),
    Backspace,
    Left,
    Right,
    Enter,
    Esc,
    /// A consumed-but-meaningless sequence (Up/Down, paging, unknown
    /// CSI, control bytes) — explicit so no arm smuggles a NUL into
    /// the buffer.
    Ignore,
}

/// One parsed input item: a command key (normal modes) or a text key
/// (a text input is open). The MODE picks the interpretation at the
/// loop — bytes → keys is interpretation, so it can't live in the
/// stdin thread (which doesn't know the mode): a context-free parse
/// would eat the letters j/k/g/b/y/n/o/q out of typed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AnyKey {
    Cmd(Key),
    Text(TextKey),
}

/// Parse ONE key from the head of `bytes` under the given
/// interpretation; returns the key and the bytes consumed, or `None`
/// for an unmapped head byte (caller skips 1). Incremental so the loop
/// can re-pick the interpretation between keys — a pasted burst like
/// `f<subject>\r` crosses INTO input mode mid-buffer and must not have
/// its text pre-parsed as commands.
pub(super) fn parse_one(bytes: &[u8], text_mode: bool) -> Option<(AnyKey, usize)> {
    use AnyKey::{Cmd, Text};
    if bytes.is_empty() {
        return None;
    }
    // CSI sequences: arrows keep structural meaning in both modes
    // (Left/Right move the input cursor); Up/Down and paging are
    // SWALLOWED in a one-line input rather than reinterpreted.
    let csi: &[(&[u8], Key, Option<TextKey>)] = &[
        (b"\x1b[A", Key::Up, None),
        (b"\x1b[B", Key::Down, None),
        (b"\x1b[D", Key::Left, Some(TextKey::Left)),
        (b"\x1b[C", Key::Right, Some(TextKey::Right)),
        (b"\x1b[5~", Key::PageUp, None),
        (b"\x1b[6~", Key::PageDown, None),
    ];
    for (seq, cmd, text) in csi {
        if bytes.starts_with(seq) {
            return Some(match (text_mode, text) {
                (false, _) => (Cmd(*cmd), seq.len()),
                (true, Some(t)) => (Text(*t), seq.len()),
                (true, None) => (Text(TextKey::Ignore), seq.len()),
            });
        }
    }
    if bytes.starts_with(b"\x1b[") {
        // Unknown CSI (F-keys, etc.): consume through its final byte
        // so a lone Esc isn't misread out of the sequence's leading
        // bytes.
        let mut j = 2;
        while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
            j += 1;
        }
        let used = (j + 1).min(bytes.len());
        return Some((Text(TextKey::Ignore), used)); // swallowed in both modes
    }
    let b = bytes[0];
    if text_mode {
        let t = match b {
            b'\r' | b'\n' => TextKey::Enter,
            0x7f | 0x08 => TextKey::Backspace,
            0x1b => TextKey::Esc,
            c if (0x20..0x7f).contains(&c) => TextKey::Char(c),
            _ => TextKey::Ignore,
        };
        return Some((Text(t), 1));
    }
    let k = match b {
        b'k' => Key::Up,
        b'j' => Key::Down,
        b'g' => Key::Top,
        b'G' => Key::Bottom,
        b' ' => Key::Space,
        b'b' => Key::PageUp,
        b'\t' => Key::Focus,
        b'\r' | b'\n' => Key::Enter,
        0x7f | 0x08 => Key::Delete,
        b'y' => Key::Yes,
        b'n' => Key::No,
        b'o' => Key::Html,
        b'+' => Key::Plus,
        b'-' => Key::Minus,
        0x1b => Key::Escape,
        b'q' => Key::Quit,
        c if (0x20..0x7f).contains(&c) => Key::Char(c),
        _ => return Some((Text(TextKey::Ignore), 1)), // swallowed
    };
    Some((Cmd(k), 1))
}

pub(super) fn parse_keys(bytes: &[u8]) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match parse_one(&bytes[i..], false) {
            Some((AnyKey::Cmd(k), used)) => {
                keys.push(k);
                i += used;
            }
            Some((_, used)) => i += used,
            None => i += 1,
        }
    }
    keys
}

/// The opposite armed state — what a SPC toggle writes.
pub(super) fn flip_auto(mode: clank_core::vocab::AutoMode) -> clank_core::vocab::AutoMode {
    use clank_core::vocab::AutoMode;
    match mode {
        AutoMode::On => AutoMode::Off,
        AutoMode::Off => AutoMode::On,
    }
}

/// Move the agent-panel cursor within `[0, len)`, saturating at both
/// ends (no wrap). `len == 0` pins it at 0 (an empty roster has no
/// selectable rows; the panel can't be focused then anyway).
pub(super) fn move_selection(sel: usize, len: usize, down: bool) -> usize {
    let last = len.saturating_sub(1);
    if down {
        (sel + 1).min(last)
    } else {
        sel.saturating_sub(1)
    }
}

#[cfg(test)]
mod tests {
    /// Only `m`, and only while no monitor could be attached, asks the
    /// keeper for an attempt: a refresh, a move or any other key is not
    /// a reason to start one.
    #[test]
    fn only_m_while_unattached_asks_for_a_monitor() {
        assert!(retries_monitor(Key::Char(b'm'), true));
        assert!(!retries_monitor(Key::Char(b'm'), false));
        for key in [
            Key::Space,
            Key::Enter,
            Key::Up,
            Key::Escape,
            Key::Focus,
            Key::Char(b'r'),
            Key::Char(b'b'),
            Key::Char(b'a'),
            Key::Char(b'M'),
        ] {
            assert!(!retries_monitor(key, true), "{key:?}");
        }
    }

    #[test]
    fn every_displayed_event_key_activates_the_action_it_names() {
        // Driven from the action list itself, not a hand-written key
        // table: a future action gets this coverage for free, which
        // is the drift that made `o` and `a` inert to begin with.
        for a in [
            EventAction::OpenBrowser,
            EventAction::Ack,
            EventAction::Back,
        ] {
            let (key, label) = event_action_key(a);
            let offered = [a];
            assert_eq!(
                event_hotkey(key, &offered),
                Some(a),
                "the key displayed as `{label}` must activate {a:?}"
            );
        }
    }

    #[test]
    fn event_hotkeys_are_gated_on_the_action_being_offered() {
        // A no-URL event has no browser row and a handled event has no
        // ack row; their keys must be inert rather than firing at
        // something that is not there.
        let none: Vec<EventAction> = event_actions(false, false, false, false);
        assert_eq!(event_hotkey(Key::Html, &none), None, "no URL → `o` inert");
        assert_eq!(
            event_hotkey(Key::Char(b'a'), &none),
            None,
            "handled → ack inert"
        );

        let both = event_actions(true, false, true, false);
        assert_eq!(
            event_hotkey(Key::Html, &both),
            Some(EventAction::OpenBrowser)
        );
        assert_eq!(event_hotkey(Key::Char(b'a'), &both), Some(EventAction::Ack));
    }

    #[test]
    fn tab_never_acks_and_the_letter_a_does() {
        // MUST start from raw bytes. The whole hazard was that `\t`
        // and `a` became the same `Key`, so a test starting from a
        // `Key` value starts after the bug (codex on 6028cb0).
        let key_of = |b: &[u8]| {
            let keys = parse_keys(b);
            assert_eq!(keys.len(), 1, "one key per byte here: {keys:?}");
            keys[0]
        };
        let actions = event_actions(true, false, true, false);

        let tab = key_of(b"\t");
        assert_eq!(tab, Key::Focus, "Tab stays the focus key");
        assert_eq!(
            event_hotkey(tab, &actions),
            None,
            "Tab must NEVER ack — it is navigation, and ack is destructive"
        );

        let letter = key_of(b"a");
        assert_ne!(letter, Key::Focus, "`a` must survive the parse as itself");
        assert_eq!(
            event_hotkey(letter, &actions),
            Some(EventAction::Ack),
            "the advertised `a` must actually ack"
        );

        // And `o` likewise, through the parser.
        assert_eq!(
            event_hotkey(key_of(b"o"), &actions),
            Some(EventAction::OpenBrowser)
        );
    }

    #[test]
    fn the_letter_a_still_means_focus_where_it_always_did() {
        // Splitting the parse must not retire the alias: every site
        // that documented `a` as focus keeps it.
        use crate::cli::teams_config::RosterRole;
        use clank_core::vocab::AutoMode;
        let agents = [agent_row("claude", RosterRole::Master, AutoMode::On)];
        assert_eq!(
            agent_panel_action(
                0,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Char(b'a')
            ),
            agent_panel_action(
                0,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Focus
            ),
            "panel: `a` and Tab both leave focus"
        );
        let acts = [DetailAction::Back];
        assert!(matches!(
            agent_detail_nav(0, &acts, Key::Char(b'a')),
            DetailNav::Back
        ));
        assert!(matches!(doc_nav(Key::Char(b'a'), 10), DocNav::Back));
    }

    #[test]
    fn the_purge_choosers_advertised_a_now_reaches_it() {
        // Collateral proof the parse was the defect: this arm existed
        // all along and was unreachable, because `a` never survived
        // the parser.
        let keys = parse_keys(b"a");
        assert!(matches!(
            purge_choice_nav(1, keys[0]),
            PlanNavPurge::Choose(PurgeChoice::Artifacts)
        ));
    }

    #[test]
    fn event_detail_nav_routes_keys_to_actions() {
        // The action seam (tui-github-event-page): Enter on a row
        // RETURNS the action — the loop performs the IO — so
        // open-in-browser and ack are pinned here without spawning
        // anything, exactly like the plan page's nav.
        use super::{EventAction, EventNav, event_actions, event_detail_nav};
        let actions = event_actions(true, false, true, false);
        assert_eq!(
            actions,
            vec![
                EventAction::OpenBrowser,
                EventAction::Ack,
                EventAction::Back
            ]
        );
        assert_eq!(
            event_detail_nav(0, &actions, Key::Enter, 5, 0),
            EventNav::Act(EventAction::OpenBrowser)
        );
        assert_eq!(
            event_detail_nav(1, &actions, Key::Enter, 5, 0),
            EventNav::Act(EventAction::Ack)
        );
        assert_eq!(
            event_detail_nav(0, &actions, Key::Down, 5, 0),
            EventNav::Sel(1)
        );
        // Down at the LAST button crosses into the details body —
        // the plan page's continuous buttons→document model.
        assert_eq!(
            event_detail_nav(2, &actions, Key::Down, 5, 0),
            EventNav::Scroll(1)
        );
        assert_eq!(
            event_detail_nav(2, &actions, Key::Up, 5, 3),
            EventNav::Scroll(-1),
            "Up climbs back out through the body top"
        );
        assert_eq!(
            event_detail_nav(0, &actions, Key::PageDown, 5, 0),
            EventNav::Scroll(5)
        );
        // q returns to the log — the page never quits the TUI.
        assert_eq!(
            event_detail_nav(0, &actions, Key::Quit, 5, 0),
            EventNav::Back
        );
        assert_eq!(
            event_detail_nav(0, &actions, Key::Up, 5, 0),
            EventNav::Sel(0)
        );
        assert_eq!(
            event_detail_nav(1, &actions, Key::Escape, 5, 0),
            EventNav::Back
        );
        // Degraded menu: no URL, handled → only Back, and Enter on it
        // closes.
        let only_back = event_actions(false, false, false, false);
        assert_eq!(
            event_detail_nav(0, &only_back, Key::Enter, 5, 0),
            EventNav::Act(EventAction::Back)
        );
    }

    use super::*;
    use crate::cli::status_tui::fixtures::agent_row;

    #[test]
    fn parse_keys_recognizes_arrows_paging_and_vi_keys() {
        use Key::*;
        let got: Vec<_> = parse_keys(b"jk gGq")
            .iter()
            .map(std::mem::discriminant)
            .collect();
        let want: Vec<_> = [Down, Up, Space, Top, Bottom, Quit]
            .iter()
            .map(std::mem::discriminant)
            .collect();
        assert_eq!(got, want, "vi keys + space");
        // CSI escape sequences (arrows, PgUp/PgDn), even back-to-back.
        let csi: Vec<_> = parse_keys(b"\x1b[A\x1b[B\x1b[5~\x1b[6~")
            .iter()
            .map(std::mem::discriminant)
            .collect();
        let want_csi: Vec<_> = [Up, Down, PageUp, PageDown]
            .iter()
            .map(std::mem::discriminant)
            .collect();
        assert_eq!(csi, want_csi, "arrows + page keys");
        // Printable bytes without a binding now parse as Char (the plan
        // page's mode-scoped hotkeys / future text input); NON-printable
        // unmapped bytes are still dropped.
        assert_eq!(
            parse_keys(b"xz."),
            vec![Char(b'x'), Char(b'z'), Char(b'.')],
            "printables fall through as Char"
        );
        assert!(parse_keys(b"\x01\x02").is_empty(), "control bytes ignored");
    }

    // ── tui-plan-actions-page: row derivation + routing ──

    fn active_st() -> PlanPageState {
        PlanPageState::Active { repo_paused: false }
    }

    #[test]
    fn plan_actions_active_page_has_stash_force_finish_and_purge() {
        use PlanAction::*;
        assert_eq!(
            plan_actions(active_st()),
            vec![OpenHtml, Stash, ForceFinish, Purge, Back]
        );
    }

    #[test]
    fn a_paused_repo_adds_no_row_to_the_plan_page() {
        // Pause is repo state driven by the global `b`; the plan page
        // must not grow a per-plan block toggle again.
        let st = PlanPageState::Active { repo_paused: true };
        assert_eq!(plan_actions(st), plan_actions(active_st()));
    }

    #[test]
    fn plan_actions_finished_page_swaps_the_middle_block_for_squash() {
        use PlanAction::*;
        let st = PlanPageState::Finished { multi_commit: true };
        assert_eq!(plan_actions(st), vec![OpenHtml, Squash, Purge, Back]);
        // Already-collapsed plan: nothing to squash — the row is absent.
        let one = PlanPageState::Finished {
            multi_commit: false,
        };
        assert!(!plan_actions(one).contains(&Squash));
    }

    #[test]
    fn plan_hotkeys_only_fire_for_rows_present_on_the_page() {
        use PlanAction::*;
        let active = plan_actions(active_st());
        assert_eq!(plan_hotkey(Key::Char(b's'), &active), Some(Stash));
        assert_eq!(plan_hotkey(Key::Char(b'f'), &active), Some(ForceFinish));
        assert_eq!(plan_hotkey(Key::Char(b'p'), &active), Some(Purge));
        assert_eq!(plan_hotkey(Key::Html, &active), Some(OpenHtml));
        assert_eq!(
            plan_hotkey(Key::Char(b'c'), &active),
            None,
            "no squash on active"
        );
        assert_eq!(
            plan_hotkey(Key::Char(b'b'), &active),
            None,
            "`b` is global pause, never a plan-page row"
        );
        let finished = plan_actions(PlanPageState::Finished { multi_commit: true });
        assert_eq!(plan_hotkey(Key::Char(b'c'), &finished), Some(Squash));
        assert_eq!(
            plan_hotkey(Key::Char(b's'), &finished),
            None,
            "no stash on finished"
        );
    }

    // ── a-queued-plan-has-a-page: the queued state of the same page ──

    #[test]
    fn plan_actions_queued_page_has_priority_unqueue_and_promote() {
        use PlanAction::*;
        assert_eq!(
            plan_actions(PlanPageState::Queued { priority: 500 }),
            vec![OpenHtml, Priority, Unqueue, Promote, Back]
        );
        // The active and finished lists are what they were.
        assert_eq!(
            plan_actions(active_st()),
            vec![OpenHtml, Stash, ForceFinish, Purge, Back]
        );
        assert_eq!(
            plan_actions(PlanPageState::Finished { multi_commit: true }),
            vec![OpenHtml, Squash, Purge, Back]
        );
    }

    /// A draft's page queues or promotes it, and has no html page; `e`
    /// queues and `p` promotes, since `q` is quit everywhere.
    #[test]
    fn a_draft_page_queues_or_promotes() {
        use PlanAction::*;
        let draft = plan_actions(PlanPageState::Draft);
        assert_eq!(draft, vec![QueueDraft, PromoteDraft, Back]);
        assert_eq!(plan_hotkey(Key::Char(b'e'), &draft), Some(QueueDraft));
        assert_eq!(plan_hotkey(Key::Char(b'p'), &draft), Some(PromoteDraft));
        assert_eq!(plan_hotkey(Key::Html, &draft), None);
        assert_eq!(
            plan_hotkey(Key::Char(b'e'), &plan_actions(active_st())),
            None
        );
        for action in [QueueDraft, PromoteDraft] {
            assert!(plan_action_key(action) != "q", "{action:?}");
        }
    }

    /// Sources sit last in the panel, one row each; Enter opens one. On
    /// its page `r` restarts only where Restart is offered, and Enter
    /// acts on the row under the cursor.
    #[test]
    fn a_source_row_opens_its_page_and_its_rows_act() {
        let rows = panel_rows(1, &[], 0, 1, true, 2, false);
        assert_eq!(
            &rows[rows.len() - 3..],
            [PanelRow::Drafts, PanelRow::Source(0), PanelRow::Source(1)]
        );
        assert_eq!(
            agent_panel_action(rows.len() - 1, &rows, Key::Enter),
            PanelAction::OpenSource(1)
        );
        let with = source_rows(true, &[4, 2]);
        assert_eq!(
            with,
            [SourceRow::Restart, SourceRow::Event(4), SourceRow::Event(2)]
        );
        assert_eq!(
            source_nav(0, &with, Key::Char(b'r')),
            SourceNav::Act(SourceRow::Restart)
        );
        assert_eq!(
            source_nav(2, &with, Key::Enter),
            SourceNav::Act(SourceRow::Event(2))
        );
        assert_eq!(source_nav(2, &with, Key::Down), SourceNav::Sel(2));
        let without = source_rows(false, &[4]);
        assert_eq!(source_nav(0, &without, Key::Char(b'r')), SourceNav::None);
        assert_eq!(source_nav(0, &[], Key::Enter), SourceNav::None);
        assert_eq!(source_nav(0, &without, Key::Escape), SourceNav::Back);
    }

    fn event(seq: u64) -> crate::cli::github::timeline::MergedEvent {
        crate::cli::github::timeline::MergedEvent {
            replies: Vec::new(),
            reply_history_pruned: false,
            outgoing: Vec::new(),
            recurrence: None,
            at: seq,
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
            unhandled: false,
            baseline: false,
            members: vec![crate::cli::github::timeline::MemberRef {
                woken_at: None,
                key: crate::cli::github::timeline::MemberKey {
                    agent: "alpha".into(),
                    source: "command-watch".into(),
                    seq,
                    ident: String::new(),
                },
                acked: true,
                transport: crate::cli::github::log::Transport::Command,
                content: None,
            }],
        }
    }

    /// A refresh keeps a source page's cursor on what it was on: its
    /// event through a newer one arriving above it, and through Restart
    /// going away; when that event is gone, the same row or the last.
    #[test]
    fn a_source_page_cursor_follows_its_row_through_a_refresh() {
        let before = [event(1), event(2)];
        let rows = source_rows(true, &[1, 0]);
        let pick = source_pick(&rows, 2, &before).unwrap();
        let after = [event(1), event(2), event(3)];
        assert_eq!(
            rebind_source_sel(Some(&pick), 2, &source_rows(true, &[2, 1, 0]), &after),
            3
        );
        assert_eq!(
            rebind_source_sel(Some(&pick), 2, &source_rows(false, &[2, 1, 0]), &after),
            2
        );
        let restart = source_pick(&rows, 0, &before).unwrap();
        assert_eq!(
            rebind_source_sel(Some(&restart), 0, &source_rows(true, &[2, 1, 0]), &after),
            0
        );
        let gone = [event(2)];
        assert_eq!(
            rebind_source_sel(Some(&pick), 2, &source_rows(true, &[0]), &gone),
            1
        );
    }

    /// The panel cursor on a source row stays on that row, by what the
    /// source is, through a row added before it; a removed one gives way.
    /// Agents configuring the same source share its row.
    #[test]
    fn a_panel_source_row_keeps_its_cursor_through_a_refresh() {
        let source = |agent: &str, name: &str| {
            crate::cli::source_status::ConfiguredSource::of(
                &clank_core::ids::AgentLabel::parse(agent).unwrap(),
                &clank_core::agent_config::WaitEventSource::Command(
                    clank_core::agent_config::CommandSource {
                        interrupt: false,
                        interrupt_message: None,
                        name: name.into(),
                        command: vec!["true".into()],
                        reply_command: None,
                        receipt_command: None,
                        glyph: None,
                        stop_grace: None,
                    },
                ),
            )
        };
        let before = [
            source("alpha", "a"),
            source("beta", "a"),
            source("alpha", "z"),
        ];
        assert_eq!(source_groups(&before).len(), 2, "one row for a, one for z");
        let rows = panel_rows(0, &[], 0, 0, false, 2, false);
        let at = rows.iter().position(|r| *r == PanelRow::Source(1)).unwrap();
        let anchor = capture_anchor(at, &rows, &[], &[], &[], &before);
        let after = [
            source("alpha", "a"),
            source("beta", "a"),
            source("alpha", "b"),
            source("alpha", "z"),
        ];
        let rows_after = panel_rows(0, &[], 0, 0, false, 3, false);
        assert_eq!(
            rows_after[rebind_anchor(&anchor, &rows_after, &[], &[], &[], &after)],
            PanelRow::Source(2)
        );
        assert_eq!(
            rebind_anchor(&anchor, &rows, &[], &[], &[], &before[..2]),
            add_row_index(&rows),
            "removed"
        );
    }

    /// A refresh keeps the cursor on the draft it was on, through a new
    /// draft above it and a reorder by modification time; only a draft
    /// that is gone gives way to the same row, or the last.
    #[test]
    fn the_drafts_cursor_follows_its_draft_through_a_refresh() {
        let d = |name: &str| crate::cli::queue::Draft {
            name: name.into(),
            path: std::path::PathBuf::from(format!("/r/.clank/drafts/{name}.md")),
            title: None,
            modified: None,
        };
        let before = [d("a"), d("b"), d("c")];
        let on_b = Some(before[1].path.as_path());
        assert_eq!(
            rebind_draft_sel(1, on_b, &[d("new"), d("a"), d("b"), d("c")]),
            2
        );
        assert_eq!(
            rebind_draft_sel(1, on_b, &[d("b"), d("a"), d("c")]),
            0,
            "edited"
        );
        assert_eq!(rebind_draft_sel(1, on_b, &[d("a"), d("c")]), 1, "removed");
        assert_eq!(
            rebind_draft_sel(2, Some(before[2].path.as_path()), &[d("a")]),
            0
        );
        assert_eq!(rebind_draft_sel(0, None, &[]), 0);
    }

    /// The drafts row sits under the queue, only when there are drafts,
    /// and Enter on it opens the list; the list opens a draft or goes
    /// back.
    #[test]
    fn the_drafts_row_opens_a_list_that_opens_a_draft() {
        let rows = panel_rows(1, &[], 0, 2, true, 0, false);
        assert_eq!(rows.last(), Some(&PanelRow::Drafts));
        assert_eq!(rows[rows.len() - 2], PanelRow::Queue(1));
        assert!(!panel_rows(1, &[], 0, 2, false, 0, false).contains(&PanelRow::Drafts));
        let at = rows.len() - 1;
        assert_eq!(
            agent_panel_action(at, &rows, Key::Enter),
            PanelAction::OpenDrafts
        );
        assert_eq!(agent_panel_action(at, &rows, Key::Space), PanelAction::None);
        assert_eq!(list_nav(0, 2, Key::Down), ListNav::Sel(1));
        assert_eq!(list_nav(1, 2, Key::Down), ListNav::Sel(1));
        assert_eq!(list_nav(1, 2, Key::Enter), ListNav::Open(1));
        assert_eq!(list_nav(0, 0, Key::Enter), ListNav::None, "nothing to open");
        assert_eq!(list_nav(0, 2, Key::Escape), ListNav::Back);
        assert_eq!(list_nav(0, 2, Key::Quit), ListNav::Quit);
    }

    /// `u` and `p` are hotkeys from any row; `p` is purge on a plan
    /// page and promote on a queued one, which never share a page.
    #[test]
    fn queued_page_hotkeys() {
        use PlanAction::*;
        let queued = plan_actions(PlanPageState::Queued { priority: 500 });
        assert_eq!(plan_hotkey(Key::Char(b'u'), &queued), Some(Unqueue));
        assert_eq!(plan_hotkey(Key::Char(b'p'), &queued), Some(Promote));
        assert_eq!(plan_hotkey(Key::Html, &queued), Some(OpenHtml));
        assert_eq!(
            plan_hotkey(Key::Char(b's'), &queued),
            None,
            "no stash to hit"
        );
        let active = plan_actions(active_st());
        assert_eq!(plan_hotkey(Key::Char(b'p'), &active), Some(Purge));
        assert_eq!(plan_hotkey(Key::Char(b'u'), &active), None);
    }

    /// The drop is offered on a STASHED page and nowhere else.
    ///
    /// Asserted over every state rather than on the stashed one alone:
    /// "stashed pages have it" is satisfied by an action present
    /// everywhere, and an irreversible verb on a queued or active
    /// plan's page would be the worst possible misfire — those have
    /// no stash to drop, so it would act on somebody else's.
    #[test]
    fn only_a_stashed_page_offers_the_drop() {
        use PlanAction::DropStash;
        let has = |st| plan_actions(st).contains(&DropStash);
        assert!(has(PlanPageState::Stashed));
        assert!(!has(PlanPageState::Queued { priority: 500 }));
        assert!(!has(PlanPageState::Active { repo_paused: false }));
        assert!(!has(PlanPageState::Finished { multi_commit: true }));
        assert!(!has(PlanPageState::Finished {
            multi_commit: false
        }));
    }

    /// Its key fires only where the action is, like every other one.
    #[test]
    fn the_drop_key_is_inert_off_a_stashed_page() {
        assert_eq!(
            plan_hotkey(Key::Char(b'd'), &plan_actions(PlanPageState::Stashed)),
            Some(PlanAction::DropStash)
        );
        assert_eq!(
            plan_hotkey(
                Key::Char(b'd'),
                &plan_actions(PlanPageState::Active { repo_paused: false })
            ),
            None,
            "`d` on an active plan must do nothing at all"
        );
    }

    /// A stashed plan can be read, opened and restored — nothing an
    /// active plan's history needs (every-object-in-the-tui-has-a-page).
    #[test]
    fn a_stashed_plan_page_offers_restore() {
        use PlanAction::*;
        let stashed = plan_actions(PlanPageState::Stashed);
        assert_eq!(stashed, vec![OpenHtml, Restore, DropStash, Back]);
        assert_eq!(plan_hotkey(Key::Char(b'r'), &stashed), Some(Restore));
        assert_eq!(plan_hotkey(Key::Char(b's'), &stashed), None);
        assert_eq!(
            plan_hotkey(Key::Char(b'r'), &plan_actions(active_st())),
            None
        );
    }

    /// Every key a plan row ADVERTISES fires that row. The priority
    /// row showed `p` while `p` opened promote, and hotkeys dispatch
    /// before the cursor does, so the advertised key confirmed a
    /// different action entirely — on a page where the neighbouring
    /// rows are purge and promote (one-menu-not-five).
    #[test]
    fn every_plan_key_fires_the_row_that_shows_it() {
        let states = [
            PlanPageState::Queued { priority: 500 },
            PlanPageState::Active { repo_paused: false },
            PlanPageState::Finished { multi_commit: true },
            PlanPageState::Stashed,
        ];
        for st in states {
            let actions = plan_actions(st);
            for a in &actions {
                let shown = plan_action_key(*a);
                if shown == "esc" {
                    continue; // reached by esc, advertises no letter
                }
                let key = match shown {
                    "o" => Key::Html,
                    k => Key::Char(k.as_bytes()[0]),
                };
                assert_eq!(
                    plan_hotkey(key, &actions),
                    Some(*a),
                    "{a:?} shows `{shown}` but that key fires {:?} in {st:?}",
                    plan_hotkey(key, &actions)
                );
            }
            // And no two rows ON THE SAME PAGE claim one key, which is
            // what makes the check above decidable.
            let mut keys: Vec<&str> = actions.iter().map(|a| plan_action_key(*a)).collect();
            keys.retain(|k| *k != "esc");
            let mut sorted = keys.clone();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(
                sorted.len(),
                keys.len(),
                "duplicate key in {st:?}: {keys:?}"
            );
        }
    }

    /// Walking down past the last row enters the document, and `↑` at
    /// its first line comes back out onto that row. Only inside does
    /// `↑` scroll (the-plan-page-cursor-enters-the-document,
    /// one-menu-not-five).
    #[test]
    fn the_document_is_entered_and_left_through_its_top() {
        let actions = plan_actions(PlanPageState::Active { repo_paused: false });
        let last = actions.len() - 1;
        let doc = document_focus(&actions);
        assert_eq!(doc, actions.len(), "one past the last row is the document");

        // Down off the last row enters it.
        assert_eq!(
            plan_detail_nav(last, &actions, Key::Down, 10, 0),
            PlanNav::Sel(doc)
        );
        // Down again scrolls, rather than walking further.
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Down, 10, 0),
            PlanNav::Scroll(1)
        );
        // Up inside scrolls back.
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Up, 10, 5),
            PlanNav::Scroll(-1)
        );
        // Up AT THE TOP leaves, landing on the last row — not
        // swallowed, and not left with `esc back` lit for the whole
        // read.
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Up, 10, 0),
            PlanNav::Sel(last)
        );
    }

    /// The priority row OPENS a page now. It was a value control with
    /// four keys — `←→` ±10, `PgUp/PgDn` ±100 — none of which a row
    /// can teach, so they lived in the footer. On a page they can be
    /// said out loud, and the number can simply be typed
    /// (one-menu-not-five).
    #[test]
    fn the_priority_row_opens_its_page() {
        let actions = plan_actions(PlanPageState::Queued { priority: 500 });
        let prio = actions
            .iter()
            .position(|a| *a == PlanAction::Priority)
            .unwrap();
        assert_eq!(
            plan_detail_nav(prio, &actions, Key::Enter, 10, 0),
            PlanNav::Priority,
            "enter opens the page"
        );
        // And the row's own keys are the document's again, because the
        // row no longer claims them.
        assert_eq!(
            plan_detail_nav(prio, &actions, Key::PageDown, 10, 0),
            PlanNav::Scroll(10)
        );
        assert_eq!(
            plan_detail_nav(prio, &actions, Key::PageUp, 10, 0),
            PlanNav::Scroll(-10)
        );
    }

    /// The page nudges, pages, and takes a typed number. Nothing is
    /// written until Enter: a half-typed number must not become the
    /// plan's priority, so leaving cancels.
    #[test]
    fn the_priority_page_nudges_or_is_typed() {
        use PriorityNav::*;
        assert_eq!(priority_page_nav(500, Key::Right), Set(510));
        assert_eq!(priority_page_nav(500, Key::Left), Set(490));
        assert_eq!(priority_page_nav(500, Key::PageDown), Set(600));
        assert_eq!(priority_page_nav(500, Key::PageUp), Set(400));
        assert_eq!(priority_page_nav(500, Key::Up), Set(501));
        assert_eq!(priority_page_nav(500, Key::Down), Set(499));
        // The ends absorb.
        assert_eq!(priority_page_nav(995, Key::Right), Set(PRIORITY_MAX));
        assert_eq!(priority_page_nav(999, Key::PageDown), Set(PRIORITY_MAX));
        assert_eq!(priority_page_nav(5, Key::Left), Set(0));
        assert_eq!(priority_page_nav(0, Key::PageUp), Set(0));
        // Typed, digit by digit, and rubbed out the same way.
        assert_eq!(priority_page_nav(0, Key::Char(b'4')), Set(4));
        assert_eq!(priority_page_nav(4, Key::Char(b'2')), Set(42));
        assert_eq!(priority_page_nav(42, Key::Char(b'0')), Set(420));
        assert_eq!(
            priority_page_nav(420, Key::Char(b'9')),
            Set(PRIORITY_MAX),
            "a fifth digit cannot exceed the range"
        );
        assert_eq!(priority_page_nav(420, Key::Delete), Set(42));
        // Committed only on Enter; leaving writes nothing.
        assert_eq!(priority_page_nav(420, Key::Enter), Commit(420));
        assert_eq!(priority_page_nav(420, Key::Escape), Cancel);
        assert_eq!(priority_page_nav(420, Key::Quit), Quit);
        assert_eq!(priority_page_nav(420, Key::Char(b'z')), None);
    }

    /// Two queue files parsing to one name — even one priority — are
    /// two entries; a page means exactly the file it opened, follows a
    /// lone rename, and closes rather than guess between survivors.
    #[test]
    fn a_queued_page_resolves_its_own_entry_among_duplicates() {
        use std::path::{Path, PathBuf};
        // Three files, two of which parse to the same name AND
        // priority (the lenient parse): only the file tells them apart.
        let items = [
            ("foo".to_string(), PathBuf::from("/q/foo.md")),
            ("foo".to_string(), PathBuf::from("/q/999-foo.md")),
            ("bar".to_string(), PathBuf::from("/q/200-bar.md")),
        ];
        fn key(i: &(String, PathBuf)) -> (&str, &Path) {
            (i.0.as_str(), i.1.as_path())
        }
        let at = |name: &str, path: &str| {
            resolve_queued(&items, name, Path::new(path), key).map(|i| i.1.to_str().unwrap())
        };
        assert_eq!(at("foo", "/q/999-foo.md"), Some("/q/999-foo.md"));
        assert_eq!(at("foo", "/q/foo.md"), Some("/q/foo.md"));
        // Exact gone, name ambiguous: no guess.
        assert_eq!(at("foo", "/q/300-foo.md"), None);
        // Exact gone, name unique: the rename is followed.
        assert_eq!(at("bar", "/q/900-bar.md"), Some("/q/200-bar.md"));
        assert_eq!(at("nope", "/q/001-nope.md"), None);
    }

    #[test]
    fn plan_detail_nav_moves_activates_scrolls_and_backs_out() {
        let actions = plan_actions(active_st());
        let last = actions.len() - 1;
        assert_eq!(
            plan_detail_nav(0, &actions, Key::Down, 10, 0),
            PlanNav::Sel(1)
        );
        assert_eq!(
            plan_detail_nav(0, &actions, Key::Up, 10, 0),
            PlanNav::Sel(0)
        );
        assert_eq!(
            plan_detail_nav(0, &actions, Key::Enter, 10, 0),
            PlanNav::Act(PlanAction::OpenHtml)
        );
        assert_eq!(
            plan_detail_nav(0, &actions, Key::Escape, 10, 0),
            PlanNav::Back
        );
        // A hotkey acts regardless of the cursor.
        assert_eq!(
            plan_detail_nav(0, &actions, Key::Char(b'p'), 10, 0),
            PlanNav::Act(PlanAction::Purge)
        );
        // Paging keys scroll the document body from any row.
        assert_eq!(
            plan_detail_nav(0, &actions, Key::PageDown, 10, 0),
            PlanNav::Scroll(10)
        );
        assert_eq!(
            plan_detail_nav(0, &actions, Key::Space, 10, 0),
            PlanNav::Scroll(10)
        );
        assert_eq!(
            plan_detail_nav(0, &actions, Key::PageUp, 10, 0),
            PlanNav::Scroll(-10)
        );
        // ── the options→document crossing (the-plan-page-cursor-enters-the-document) ──
        // ↓ on the LAST button moves focus into the document — the
        // panel's step into the log — and does not scroll yet.
        let doc = document_focus(&actions);
        assert_eq!(
            plan_detail_nav(last, &actions, Key::Down, 10, 0),
            PlanNav::Sel(doc)
        );
        // With the document focused, ↓ scrolls and keeps scrolling.
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Down, 10, 0),
            PlanNav::Scroll(1)
        );
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Down, 10, 5),
            PlanNav::Scroll(1)
        );
        // ↑ climbs back out THROUGH the document's top: unscroll first,
        // then return to the last button.
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Up, 10, 3),
            PlanNav::Scroll(-1)
        );
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Up, 10, 0),
            PlanNav::Sel(last),
            "at the document top, ↑ returns to the buttons"
        );
        // Nothing to select in prose: Enter is a no-op there, so a
        // stale keypress cannot fire `back`.
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Enter, 10, 4),
            PlanNav::None
        );
        assert_eq!(
            plan_detail_nav(doc, &actions, Key::Escape, 10, 4),
            PlanNav::Back,
            "esc still leaves from the document"
        );
        // A scrolled document never hijacks ↑ from a button.
        assert_eq!(
            plan_detail_nav(1, &actions, Key::Up, 10, 5),
            PlanNav::Sel(0)
        );
        assert_eq!(
            plan_detail_nav(last, &actions, Key::Up, 10, 5),
            PlanNav::Sel(last - 1),
            "the last button is a button, not the document"
        );
    }

    /// The refresh carries the cursor by identity. A plan finishing
    /// is the shape change that matters: `Stash` and `ForceFinish`
    /// leave, `Squash` may arrive, and every index after them shifts.
    #[test]
    fn plan_sel_rebinds_by_action_across_a_finish() {
        use PlanAction::*;
        let active = plan_actions(active_st());
        let finished = plan_actions(PlanPageState::Finished { multi_commit: true });
        assert_eq!(active, vec![OpenHtml, Stash, ForceFinish, Purge, Back]);
        assert_eq!(finished, vec![OpenHtml, Squash, Purge, Back]);
        let at = |list: &[PlanAction], a: PlanAction| list.iter().position(|x| *x == a).unwrap();

        // Retained actions keep their identity at the new index.
        for a in [OpenHtml, Purge, Back] {
            assert_eq!(
                rebind_page_sel(&active, at(&active, a), &finished),
                at(&finished, a),
                "{a:?} stays {a:?}"
            );
        }
        // A clamp would have put ForceFinish (2) on Purge (2): the
        // destructive retargeting this exists to prevent.
        assert_eq!(
            rebind_page_sel(&active, at(&active, ForceFinish), &finished),
            document_focus(&finished),
            "a vanished action falls back to the document, where Enter does nothing"
        );
        assert_eq!(
            rebind_page_sel(&active, at(&active, Stash), &finished),
            document_focus(&finished)
        );
        // Document focus survives both shrink and growth, at the new
        // length each way.
        assert_eq!(
            rebind_page_sel(&active, document_focus(&active), &finished),
            document_focus(&finished)
        );
        assert_eq!(
            rebind_page_sel(&finished, document_focus(&finished), &active),
            document_focus(&active)
        );
        // An index past the document (never produced, but a refresh
        // must not trust one) lands on the document too.
        assert_eq!(
            rebind_page_sel(&active, 99, &finished),
            document_focus(&finished)
        );
    }

    /// Drop is a one-keystroke confirm like every other destructive
    /// action on the plan page, and it defaults to NO. Typing the stem
    /// used to be the gate; git's reflog was already the safeguard the
    /// gate was imitating, so what is left is the cost of one `y`.
    #[test]
    fn dropping_takes_one_keystroke_and_never_enter() {
        let drop = ConfirmAction::PurgeDrop { commits: 7 };
        assert!(drop.is_plan_page(), "it is a plan-page confirm");
        assert!(!drop.default_yes(), "and Enter must not confirm it");
        assert_eq!(confirm_decision(drop, Key::Yes), Some(true));
        for cancel in [Key::No, Key::Escape, Key::Quit, Key::Enter] {
            assert_eq!(
                confirm_decision(drop, cancel),
                Some(false),
                "{cancel:?} cancels"
            );
        }
        // Nothing else on that page confirms on Enter either, so the
        // drop is not a special case that could drift back.
        for other in [
            ConfirmAction::PurgeArtifacts,
            ConfirmAction::StashPlan,
            ConfirmAction::UnqueuePlan,
        ] {
            assert!(!other.default_yes(), "{other:?} defaults no too");
        }
    }

    #[test]
    fn purge_choice_nav_routes_both_choices_and_escape() {
        assert_eq!(
            purge_choice_nav(0, Key::Char(b'a')),
            PlanNavPurge::Choose(PurgeChoice::Artifacts)
        );
        assert_eq!(
            purge_choice_nav(0, Key::Char(b'd')),
            PlanNavPurge::Choose(PurgeChoice::Drop)
        );
        assert_eq!(
            purge_choice_nav(1, Key::Enter),
            PlanNavPurge::Choose(PurgeChoice::Drop),
            "enter follows the cursor"
        );
        assert_eq!(
            purge_choice_nav(0, Key::Escape),
            PlanNavPurge::Choose(PurgeChoice::Back)
        );
    }

    #[test]
    fn plan_page_confirms_default_no_and_return_to_the_page() {
        for a in [
            ConfirmAction::StashPlan,
            ConfirmAction::RestorePlan,
            ConfirmAction::DropStashedPlan {
                commits: 11,
                identity: crate::cli::stash::StashIdentity {
                    fingerprint: 0,
                    at: [0u8; 20],
                },
            },
            ConfirmAction::PurgeArtifacts,
            ConfirmAction::PurgeDrop { commits: 7 },
        ] {
            assert!(!a.default_yes(), "{a:?} must never Enter-confirm");
            assert!(a.is_plan_page());
        }
    }

    // ── tui-plan-actions-page M3: text input ──

    #[test]
    fn text_mode_reads_bound_letters_as_text() {
        // The whole reason parsing is mode-scoped: j/k/y/n/o/q are
        // commands in normal modes but LETTERS in an input.
        let bytes = b"jkyq nob";
        let mut i = 0;
        let mut typed = String::new();
        while i < bytes.len() {
            let (k, used) = parse_one(&bytes[i..], true).unwrap();
            if let AnyKey::Text(TextKey::Char(c)) = k {
                typed.push(c as char);
            }
            i += used;
        }
        assert_eq!(typed, "jkyq nob");
        // And the same bytes in command mode are commands, not text.
        assert!(matches!(
            parse_one(b"j", false),
            Some((AnyKey::Cmd(Key::Down), 1))
        ));
    }

    #[test]
    fn text_mode_arrows_move_and_updown_is_swallowed() {
        assert!(matches!(
            parse_one(b"\x1b[D", true),
            Some((AnyKey::Text(TextKey::Left), 3))
        ));
        assert!(matches!(
            parse_one(b"\x1b[C", true),
            Some((AnyKey::Text(TextKey::Right), 3))
        ));
        assert!(matches!(
            parse_one(b"\x1b[A", true),
            Some((AnyKey::Text(TextKey::Ignore), 3)),
        ));
        assert!(matches!(
            parse_one(b"\x1b", true),
            Some((AnyKey::Text(TextKey::Esc), 1))
        ));
    }

    #[test]
    fn text_input_edits_at_the_cursor() {
        let mut ti = TextInput::default();
        for c in b"helo" {
            text_input_nav(&mut ti, TextKey::Char(*c));
        }
        // Fix the typo: ← ← insert l
        text_input_nav(&mut ti, TextKey::Left);
        text_input_nav(&mut ti, TextKey::Left);
        text_input_nav(&mut ti, TextKey::Char(b'l'));
        assert_eq!(ti.buf, "helllo".replace("lll", "ll"), "insert at cursor");
        assert_eq!(ti.buf, "hello");
        // Backspace removes BEFORE the cursor.
        text_input_nav(&mut ti, TextKey::Backspace);
        assert_eq!(ti.buf, "helo");
        // Right clamps at the end; Left at 0.
        for _ in 0..20 {
            text_input_nav(&mut ti, TextKey::Right);
        }
        assert_eq!(ti.cursor, ti.buf.len());
        for _ in 0..20 {
            text_input_nav(&mut ti, TextKey::Left);
        }
        assert_eq!(ti.cursor, 0);
        text_input_nav(&mut ti, TextKey::Backspace); // no-op at 0
        assert_eq!(ti.buf, "helo");
        assert_eq!(text_input_nav(&mut ti, TextKey::Enter), InputNav::Submit);
        assert_eq!(text_input_nav(&mut ti, TextKey::Esc), InputNav::Cancel);
    }

    #[test]
    fn composed_squash_message_passes_finish_validation() {
        use crate::cli::finish::validate_finish_message as validate;
        // The raw one-line input — the shipped bug — is REJECTED.
        assert!(
            validate(Some("collapse it all"), "my-plan").is_err(),
            "subject-only must fail (tui-squash-message-body repro)"
        );
        // Typed subject + the plan's real finalize body passes.
        let real = compose_squash_message(
            "collapse it all",
            "the plan landed in five steps; one commit reads better",
            TUI_SQUASH_PROVENANCE,
        );
        validate(Some(&real), "my-plan").expect("subject + finalize body");
        assert!(real.contains("\n\nthe plan landed"));
        // Legacy plan (no finalize body) → provenance fallback passes.
        let legacy = compose_squash_message("collapse it all", "  ", TUI_SQUASH_PROVENANCE);
        validate(Some(&legacy), "my-plan").expect("provenance fallback");
        assert!(legacy.contains("predates mandatory finish messages"));
    }

    #[test]
    fn prefilled_input_starts_with_cursor_at_the_end() {
        let ti = TextInput::prefilled("subject line");
        assert_eq!(ti.buf, "subject line");
        assert_eq!(ti.cursor, ti.buf.len());
    }

    #[test]
    fn parse_keys_recognizes_panel_focus_keys() {
        use Key::*;
        // Tab and `a` are now DISTINCT at the parse — both still act
        // as focus, but each site opts in, so a page can bind `a`
        // without Tab performing it (tui-event-page-hotkeys).
        let got: Vec<_> = parse_keys(b"\ta\x1b")
            .iter()
            .map(std::mem::discriminant)
            .collect();
        let want: Vec<_> = [Focus, Char(b'a'), Escape]
            .iter()
            .map(std::mem::discriminant)
            .collect();
        assert_eq!(got, want, "tab focuses, `a` stays a letter, esc leaves");
        // Left arrow (← / CSI D) is its own key (the commit-detail back
        // key) — consumed whole, NOT misread as a lone Esc from the CSI's
        // leading bytes.
        assert_eq!(
            parse_keys(b"\x1b[D")
                .iter()
                .map(std::mem::discriminant)
                .collect::<Vec<_>>(),
            vec![std::mem::discriminant(&Key::Left)],
            "left arrow → one Key::Left, no stray Escape"
        );
        // Right arrow (→ / CSI C) is its own key (cycles a detail toggle),
        // consumed whole like the left arrow.
        assert_eq!(
            parse_keys(b"\x1b[C")
                .iter()
                .map(std::mem::discriminant)
                .collect::<Vec<_>>(),
            vec![std::mem::discriminant(&Key::Right)],
            "right arrow → one Key::Right, no stray Escape"
        );
    }

    #[test]
    fn flip_auto_inverts() {
        use clank_core::vocab::AutoMode;
        assert_eq!(flip_auto(AutoMode::On), AutoMode::Off);
        assert_eq!(flip_auto(AutoMode::Off), AutoMode::On);
    }

    #[test]
    fn toggle_focus_enters_panel_only_with_a_roster() {
        // From the log: enter the panel at row 0 — but only if there are
        // agents to focus; an empty roster stays on the log.
        assert_eq!(Mode::LogScroll.toggle_focus(2), Mode::AgentPanel { sel: 0 });
        assert_eq!(Mode::LogScroll.toggle_focus(0), Mode::LogScroll);
        // From any agent-region mode (panel, picker, confirm): back to log.
        assert_eq!(Mode::AgentPanel { sel: 1 }.toggle_focus(2), Mode::LogScroll);
        assert_eq!(Mode::AddPicker { sel: 0 }.toggle_focus(2), Mode::LogScroll);
        assert_eq!(
            Mode::Confirm {
                action: ConfirmAction::RemoveAgent { idx: 0 }
            }
            .toggle_focus(2),
            Mode::LogScroll
        );
    }

    #[test]
    fn move_selection_saturates_at_both_ends() {
        assert_eq!(move_selection(0, 3, false), 0, "up at top stays put");
        assert_eq!(move_selection(0, 3, true), 1, "down advances");
        assert_eq!(move_selection(2, 3, true), 2, "down at bottom stays put");
        assert_eq!(move_selection(2, 3, false), 1, "up retreats");
        assert_eq!(move_selection(0, 0, true), 0, "empty roster pins at 0");
    }

    #[test]
    fn clearing_the_session_is_offered_only_while_there_is_something_to_clear() {
        use crate::cli::teams_config::RosterRole;
        for role in [RosterRole::Master, RosterRole::Commit] {
            assert!(
                detail_actions(role, false, true).contains(&DetailAction::ClearSession),
                "{role:?}, clearable"
            );
            assert!(
                !detail_actions(role, false, false).contains(&DetailAction::ClearSession),
                "{role:?}, nothing to clear"
            );
        }
    }

    /// The probe walks a tool's whole store when a session is missing,
    /// so it is asked once per session an open page shows: not again
    /// for a rebuild, afresh for a different session, never off the
    /// page, and again when the page is opened again.
    #[test]
    fn the_probe_is_asked_once_for_each_session_an_open_page_shows() {
        use crate::cli::status_tui::fixtures::bound;
        use crate::cli::teams_config::RosterRole;
        use clank_core::vocab::{AutoMode, Tool};
        let mut agents = vec![agent_row("grok", RosterRole::Commit, AutoMode::On)];
        agents[0].session = Some(bound(Tool::Grok, "session-a"));
        let asked = std::cell::RefCell::new(Vec::<String>::new());
        let probe = |_: Tool, id: &str| {
            asked.borrow_mut().push(id.to_string());
            Some(false)
        };
        let page = Mode::AgentDetail { idx: 0, sel: 0 };
        let mut seen = None;

        settle_seen_session(page, &agents, &mut seen, probe);
        settle_seen_session(page, &agents, &mut seen, probe);
        assert_eq!(*asked.borrow(), ["session-a"], "a rebuild asks nothing");

        agents[0].session = Some(bound(Tool::Grok, "session-b"));
        settle_seen_session(page, &agents, &mut seen, probe);
        assert_eq!(*asked.borrow(), ["session-a", "session-b"]);
        assert_eq!(seen.as_ref().map(|s| s.id.as_str()), Some("session-b"));

        let confirm = Mode::Confirm {
            action: ConfirmAction::ClearSession { scroll: 0 },
        };
        settle_seen_session(confirm, &agents, &mut seen, probe);
        assert_eq!(seen, None, "the answer belongs to the open page alone");
        assert_eq!(asked.borrow().len(), 2);

        agents[0].session = Some(bound(Tool::Grok, "session-c"));
        settle_seen_session(page, &agents, &mut seen, probe);
        assert_eq!(*asked.borrow(), ["session-a", "session-b", "session-c"]);

        settle_seen_session(Mode::AgentPanel { sel: 0 }, &agents, &mut seen, probe);
        assert_eq!(seen, None, "leaving the page drops the answer");
        settle_seen_session(page, &agents, &mut seen, probe);
        assert_eq!(
            *asked.borrow(),
            ["session-a", "session-b", "session-c", "session-c"],
            "opening the page again asks again"
        );
    }

    #[test]
    fn the_clear_confirm_scrolls_within_its_body() {
        assert_eq!(clear_confirm_scroll(0, Key::Down, 3), Some(1));
        assert_eq!(
            clear_confirm_scroll(3, Key::Down, 3),
            Some(3),
            "stops at the end"
        );
        assert_eq!(
            clear_confirm_scroll(0, Key::Up, 3),
            Some(0),
            "stops at the top"
        );
        assert_eq!(clear_confirm_scroll(2, Key::Top, 3), Some(0));
        assert_eq!(clear_confirm_scroll(0, Key::Bottom, 3), Some(3));
        assert_eq!(
            clear_confirm_scroll(9, Key::Up, 3),
            Some(2),
            "an offset a grown pane left past the end steps from the end"
        );
        assert_eq!(
            clear_confirm_scroll(1, Key::Yes, 3),
            None,
            "`y` answers, it does not scroll"
        );
    }

    #[test]
    fn every_agents_page_offers_clone_under_its_own_key() {
        use crate::cli::teams_config::RosterRole;
        for role in [
            RosterRole::Master,
            RosterRole::Commit,
            RosterRole::Gate,
            RosterRole::Standby,
        ] {
            let actions = detail_actions(role, true, true);
            assert!(actions.contains(&DetailAction::Clone), "{role:?}");
            let key = detail_action_key(DetailAction::Clone);
            assert_eq!(key, "l");
            assert_eq!(
                detail_hotkey(Key::Char(key.as_bytes()[0]), &actions),
                Some(DetailAction::Clone),
                "{role:?}: the key the row shows is the key that opens it"
            );
            let others: Vec<_> = actions
                .iter()
                .filter(|a| **a != DetailAction::Clone)
                .map(|a| detail_action_key(*a))
                .collect();
            assert!(!others.contains(&key), "{role:?}: {others:?}");
        }
    }

    #[test]
    fn the_clone_name_is_refused_as_it_is_typed() {
        let agents = super::super::fixtures::two_agent_snap().agents;
        let refused = |name: &str| clone_name_refusal(name, &agents);
        assert!(refused("").is_some());
        assert!(
            refused("codex").is_some_and(|why| why.contains("already on the roster")),
            "{:?}",
            refused("codex")
        );
        assert!(
            refused("carol/2").is_some_and(|why| why.contains("not a valid agent name")),
            "{:?}",
            refused("carol/2")
        );
        assert_eq!(refused("carol"), None);
    }

    #[test]
    fn detail_actions_are_reduced_for_master() {
        use crate::cli::teams_config::RosterRole;
        use DetailAction::*;
        assert_eq!(
            detail_actions(RosterRole::Master, false, false),
            vec![ToggleAuto, Info, Swap, Clone, Back]
        );
        let reviewer = vec![
            ToggleAuto,
            TierCommit,
            TierPlan,
            TierFinal,
            Info,
            PromoteToMaster,
            Swap,
            Clone,
            Remove,
            Back,
        ];
        assert_eq!(detail_actions(RosterRole::Commit, false, false), reviewer);
        assert_eq!(detail_actions(RosterRole::Gate, false, false), reviewer);
    }

    /// Losing the session must not move a selected recovery action onto Remove.
    #[test]
    fn the_detail_cursor_follows_its_action_when_the_session_is_lost() {
        use crate::cli::teams_config::RosterRole;
        use DetailAction::*;
        let found = detail_actions(RosterRole::Commit, true, false);
        let unavailable = detail_actions(RosterRole::Commit, false, false);
        let on_reopen = found.iter().position(|a| *a == Reopen).unwrap();
        assert_eq!(unavailable[on_reopen], Remove);
        assert_eq!(
            unavailable[rebind_detail_sel(&found, on_reopen, &unavailable)],
            Back
        );
        let on_remove = unavailable.iter().position(|a| *a == Remove).unwrap();
        assert_eq!(
            found[rebind_detail_sel(&unavailable, on_remove, &found)],
            Remove
        );
        assert_eq!(
            unavailable[rebind_detail_sel(&found, 99, &unavailable)],
            Back
        );
    }

    #[test]
    fn a_worker_wake_rebinds_the_cursor_before_the_frame_paints() {
        // Worker updates leave Reopen selected while the session stays found.
        use crate::cli::teams_config::RosterRole;
        use DetailAction::*;
        let agents = vec![crate::cli::status::AgentAutoRow {
            label: "codex".into(),
            role: RosterRole::Commit,
            auto_mode: clank_core::vocab::AutoMode::On,
            auto_mode_explicit: None,
            tool: "codex".into(),
            invocation: "codex".into(),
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
        }];
        let mut shown = None;
        // Frame 1: entering the page from the panel, cursor on the
        // first row. Nothing was painted before, so the requested
        // cursor stands — rebinding from nothing sent it to Back
        // (codex on 18b70d3).
        let mode = settle_detail_cursor(
            Mode::AgentDetail { idx: 0, sel: 0 },
            &agents,
            true,
            &mut shown,
        );
        assert_eq!(
            mode,
            Mode::AgentDetail { idx: 0, sel: 0 },
            "first entry keeps its cursor"
        );
        let list = shown.clone().expect("the page was painted");
        assert!(list.contains(&Reopen));
        let on_reopen = list.iter().position(|a| *a == Reopen).unwrap();
        let Mode::AgentDetail { idx, .. } = mode else {
            panic!()
        };
        // The operator moves onto reopen (a key), then a worker wake
        // reports the pane live — no key between that and the paint.
        let painted = settle_detail_cursor(
            Mode::AgentDetail {
                idx,
                sel: on_reopen,
            },
            &agents,
            true,
            &mut shown,
        );
        let Mode::AgentDetail { sel, .. } = painted else {
            panic!()
        };
        let list = shown.clone().expect("painted");
        assert!(list.contains(&Reopen));
        assert_eq!(
            list[sel], Reopen,
            "presence changes must not move the action"
        );
        // Leaving the page forgets the list; coming back is a first
        // entry again.
        settle_detail_cursor(Mode::AgentPanel { sel: 0 }, &agents, true, &mut shown);
        assert!(shown.is_none());
        let back_in = settle_detail_cursor(
            Mode::AgentDetail { idx: 0, sel: 0 },
            &agents,
            true,
            &mut shown,
        );
        assert_eq!(back_in, Mode::AgentDetail { idx: 0, sel: 0 });
    }

    #[test]
    fn reopen_is_offered_to_every_role_when_the_session_is_found() {
        use crate::cli::teams_config::RosterRole;
        for role in [
            RosterRole::Master,
            RosterRole::Commit,
            RosterRole::Plan,
            RosterRole::Final,
            RosterRole::Gate,
            RosterRole::Standby,
        ] {
            let missing = detail_actions(role, true, false);
            assert!(missing.contains(&DetailAction::Reopen), "{role:?}");
            assert_eq!(
                missing.last(),
                Some(&DetailAction::Back),
                "{role:?}: back stays last"
            );
            if role != RosterRole::Master {
                let reopen = missing.iter().position(|a| *a == DetailAction::Reopen);
                let remove = missing.iter().position(|a| *a == DetailAction::Remove);
                assert!(
                    reopen < remove,
                    "{role:?}: reopen before the destructive row"
                );
            }
            assert!(
                !detail_actions(role, false, false).contains(&DetailAction::Reopen),
                "{role:?}"
            );
        }
    }

    /// Swap is a roster replacement action for every role. Promotion
    /// remains the separate operation for making an existing reviewer
    /// master while keeping the outgoing master on the roster.
    #[test]
    fn swap_is_offered_to_every_roster_role() {
        use crate::cli::teams_config::RosterRole;
        for tier in [
            RosterRole::Commit,
            RosterRole::Plan,
            RosterRole::Final,
            RosterRole::Gate,
        ] {
            assert!(
                detail_actions(tier, false, false).contains(&DetailAction::Swap),
                "{tier:?} must be swappable"
            );
        }
        assert!(detail_actions(RosterRole::Master, false, false).contains(&DetailAction::Swap));
    }

    /// Adding a reviewer asks WHO, then WHAT they review — and the
    /// second question uses the roster's own toggle, so the add step
    /// and the agent page cannot mean different things by the same
    /// ticks (one-menu-not-five).
    #[test]
    fn adding_a_reviewer_asks_who_then_what() {
        use crate::cli::teams_config::ReviewKind;
        // The picker chooses WHO and nothing else: its arrows no
        // longer carry a hidden second question.
        assert_eq!(add_review_nav(0, Key::Escape), AddReviewNav::Back);

        // The three checkboxes are the agent page's, keys included.
        let rows = add_review_rows();
        assert_eq!(
            rows,
            vec![
                DetailAction::TierCommit,
                DetailAction::TierPlan,
                DetailAction::TierFinal
            ]
        );
        for (i, a) in rows.iter().enumerate() {
            let key = detail_action_key(*a).as_bytes()[0];
            assert_eq!(
                add_review_nav(0, Key::Char(key)),
                AddReviewNav::Toggle(*a),
                "row {i} answers its own key"
            );
        }
        assert_eq!(
            add_review_nav(1, Key::Space),
            AddReviewNav::Toggle(DetailAction::TierPlan),
            "space ticks the selected row"
        );

        // And the exclusivity is the ROSTER's, shared with the agent
        // page rather than restated here: ticking commit is not
        // plan+final.
        let mut kind = ReviewKind::Commit;
        kind = tier_after_toggle(kind, DetailAction::TierPlan).unwrap_or(kind);
        assert_eq!(kind, ReviewKind::Plan, "commit gives way to plan");
        kind = tier_after_toggle(kind, DetailAction::TierFinal).unwrap_or(kind);
        assert_eq!(kind, ReviewKind::Gate, "plan and final together");
        kind = tier_after_toggle(kind, DetailAction::TierCommit).unwrap_or(kind);
        assert_eq!(kind, ReviewKind::Commit, "commit subsumes both");
        assert_ne!(kind, ReviewKind::Gate, "commit is NOT plan+final");

        // Nothing is written until the last step.
        assert_eq!(add_review_nav(0, Key::Enter), AddReviewNav::Confirm);
        assert_eq!(add_review_nav(0, Key::Quit), AddReviewNav::Quit);
        assert_eq!(add_review_nav(0, Key::Down), AddReviewNav::MoveCursor(1));
        assert_eq!(add_review_nav(2, Key::Down), AddReviewNav::MoveCursor(2));
    }

    #[test]
    fn tier_toggle_state_machine_covers_all_transitions() {
        use crate::cli::teams_config::ReviewKind::*;
        use DetailAction::*;
        // commit is exclusive; ticking plan/final leaves commit mode.
        assert_eq!(
            tier_after_toggle(Commit, TierCommit),
            Some(Standby),
            "last box"
        );
        assert_eq!(tier_after_toggle(Commit, TierPlan), Some(Plan));
        assert_eq!(tier_after_toggle(Commit, TierFinal), Some(Final));
        // plan-only.
        assert_eq!(tier_after_toggle(Plan, TierCommit), Some(Commit));
        assert_eq!(tier_after_toggle(Plan, TierPlan), Some(Standby), "last box");
        assert_eq!(tier_after_toggle(Plan, TierFinal), Some(Gate));
        // final-only.
        assert_eq!(tier_after_toggle(Final, TierCommit), Some(Commit));
        assert_eq!(tier_after_toggle(Final, TierPlan), Some(Gate));
        assert_eq!(
            tier_after_toggle(Final, TierFinal),
            Some(Standby),
            "last box"
        );
        // gate == plan+final; unticking one leaves the other.
        assert_eq!(tier_after_toggle(Gate, TierCommit), Some(Commit));
        assert_eq!(tier_after_toggle(Gate, TierPlan), Some(Final));
        assert_eq!(tier_after_toggle(Gate, TierFinal), Some(Plan));
        // standby reviews nothing; any tick enters that tier.
        assert_eq!(tier_after_toggle(Standby, TierCommit), Some(Commit));
        assert_eq!(tier_after_toggle(Standby, TierPlan), Some(Plan));
        assert_eq!(tier_after_toggle(Standby, TierFinal), Some(Final));
    }

    #[test]
    fn agent_detail_nav_routes_menu_keys() {
        use DetailAction::*;
        let actions = [ToggleAuto, TierCommit, Remove, Back];
        assert_eq!(
            agent_detail_nav(0, &actions, Key::Down),
            DetailNav::MoveCursor(1)
        );
        assert_eq!(
            agent_detail_nav(0, &actions, Key::Up),
            DetailNav::MoveCursor(0),
            "up at the top stays"
        );
        assert_eq!(
            agent_detail_nav(1, &actions, Key::Enter),
            DetailNav::Activate(TierCommit)
        );
        assert_eq!(agent_detail_nav(0, &actions, Key::Escape), DetailNav::Back);
        assert_eq!(agent_detail_nav(0, &actions, Key::Quit), DetailNav::Quit);

        // ←/→/␣ flip a TOGGLE row in place...
        for key in [Key::Left, Key::Right, Key::Space] {
            assert_eq!(
                agent_detail_nav(0, &actions, key),
                DetailNav::Activate(ToggleAuto),
                "{key:?} cycles the toggle row"
            );
        }
        // ...but the "change" keys (←/→/␣) must NEVER fire an action row
        // (the destructive guard) — they're a no-op on Remove; only Enter
        // "selects" (activates) it, which routes to the confirm modal.
        assert_eq!(agent_detail_nav(2, &actions, Key::Left), DetailNav::None);
        assert_eq!(agent_detail_nav(2, &actions, Key::Right), DetailNav::None);
        assert_eq!(agent_detail_nav(2, &actions, Key::Space), DetailNav::None);
        assert_eq!(
            agent_detail_nav(2, &actions, Key::Enter),
            DetailNav::Activate(Remove)
        );
    }

    #[test]
    fn confirm_decision_q_cancels_and_enter_follows_default() {
        let rm = ConfirmAction::RemoveAgent { idx: 0 };
        let add = ConfirmAction::AddCandidate {
            idx: 0,
            tier: crate::cli::teams_config::ReviewKind::Commit,
        };
        // In a confirm, q CANCELS — it must not quit the TUI.
        assert_eq!(confirm_decision(rm, Key::Quit), Some(false));
        assert_eq!(confirm_decision(rm, Key::Escape), Some(false));
        assert_eq!(confirm_decision(rm, Key::No), Some(false));
        assert_eq!(confirm_decision(rm, Key::Yes), Some(true));
        // Enter follows the default: remove cancels, add confirms.
        assert_eq!(confirm_decision(rm, Key::Enter), Some(false));
        assert_eq!(confirm_decision(add, Key::Enter), Some(true));
        assert_eq!(confirm_decision(rm, Key::Up), None);
    }

    #[test]
    fn confirm_action_default_is_safe_for_remove() {
        assert!(
            !ConfirmAction::RemoveAgent { idx: 0 }.default_yes(),
            "a destructive remove defaults to No"
        );
        assert!(
            ConfirmAction::AddCandidate {
                idx: 0,
                tier: crate::cli::teams_config::ReviewKind::Commit
            }
            .default_yes(),
            "a non-destructive add defaults to Yes"
        );
    }

    #[test]
    fn detail_page_relocates_by_label_across_a_reorder() {
        use crate::cli::teams_config::RosterRole;
        use clank_core::vocab::AutoMode;
        // Detail is open on "codex", currently at index 1.
        let before = [
            agent_row("claude", RosterRole::Master, AutoMode::On),
            agent_row("codex", RosterRole::Commit, AutoMode::Off),
            agent_row("ruthless", RosterRole::Gate, AutoMode::On),
        ];
        // After an external promote, codex moved to index 0 — relocating by
        // label finds it there, NOT whatever now sits at index 1.
        let after = [
            agent_row("codex", RosterRole::Master, AutoMode::Off),
            agent_row("claude", RosterRole::Commit, AutoMode::On),
            agent_row("ruthless", RosterRole::Gate, AutoMode::On),
        ];
        let label = before[1].label.clone();
        assert_eq!(relocate_detail(&label, &before), Some(1));
        assert_eq!(
            relocate_detail(&label, &after),
            Some(0),
            "follows the agent by label across a reorder"
        );
        // Removed entirely → None (the page should close).
        let removed = [agent_row("claude", RosterRole::Master, AutoMode::On)];
        assert_eq!(relocate_detail(&label, &removed), None);
    }

    /// A wait is a cursor position of its own, sitting between its
    /// agent and whatever follows. Positions are ENUMERATED rather
    /// than derived, which is what stops a new row kind shifting every
    /// segment after it — the queue rows used to be drawn at the stash
    /// rows' offsets for exactly that reason.
    #[test]
    fn a_drawable_wait_is_a_cursor_position_between_its_agent_and_the_next() {
        let rows = panel_rows(2, &[0], 1, 2, false, 0, false);
        assert_eq!(
            rows,
            vec![
                PanelRow::Agent(0),
                PanelRow::Wait(0),
                PanelRow::Agent(1),
                PanelRow::Add,
                PanelRow::Remote,
                PanelRow::Stash(0),
                PanelRow::Queue(0),
                PanelRow::Queue(1),
            ]
        );
        assert_eq!(
            add_row_index(&rows),
            3,
            "the add row moved down by the wait"
        );

        // Stash and queue keep DISTINCT positions — the arithmetic
        // version gave them the same ones.
        assert_ne!(
            rows.iter().position(|r| *r == PanelRow::Stash(0)),
            rows.iter().position(|r| *r == PanelRow::Queue(0))
        );
    }

    /// A wait the pane cannot draw is not a place the cursor may go:
    /// landing on an invisible row is worse than not reaching it.
    #[test]
    fn an_undrawable_wait_is_not_a_cursor_position() {
        assert_eq!(
            panel_rows(2, &[], 0, 0, false, 0, false),
            vec![
                PanelRow::Agent(0),
                PanelRow::Agent(1),
                PanelRow::Add,
                PanelRow::Remote
            ]
        );
    }

    /// The remote page is a MENU: every row is a row a key acts on,
    /// and the credential and the sessions are pages rather than lines
    /// wrapped into the list (one-menu-not-five).
    #[test]
    fn the_remote_page_is_all_rows_and_no_content() {
        use RemoteAction::*;
        let off = remote_actions_for(false, true);
        assert_eq!(off, vec![Switch, Token, Sessions]);
        let on = remote_actions_for(true, true);
        assert_eq!(on, vec![Switch, Open, Phone, Token, Sessions]);
        assert_eq!(remote_actions_for(true, false), vec![Switch, Open, Phone]);
        assert_eq!(remote_actions_for(false, false), vec![Switch]);
        // No `back` row: esc is the way out, and it is in the hint.
        assert!(!on.iter().any(|a| remote_action_key(a) == "esc"));

        // Every row has a key, every key is distinct, and every key
        // fires its row from anywhere on the page.
        let keys: Vec<&str> = on.iter().map(remote_action_key).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), keys.len(), "distinct keys: {keys:?}");
        for (i, a) in on.iter().enumerate() {
            let key = match remote_action_key(a) {
                "o" => Key::Html,
                k => Key::Char(k.as_bytes()[0]),
            };
            assert_eq!(
                remote_page_nav(0, &on, key),
                RemoteNav::Activate(a.clone()),
                "row {i} ({a:?}) does not answer its own key"
            );
        }
        // A key for a row that is not on the page does nothing.
        assert_eq!(remote_page_nav(0, &off, Key::Html), RemoteNav::None);
        assert_eq!(remote_page_nav(0, &off, Key::Char(b'p')), RemoteNav::None);

        // Enter takes the selected row; space ticks the one checkbox.
        assert_eq!(
            remote_page_nav(1, &off, Key::Enter),
            RemoteNav::Activate(Token)
        );
        assert_eq!(
            remote_page_nav(2, &off, Key::Space),
            RemoteNav::Activate(Switch)
        );
        assert_eq!(remote_page_nav(0, &on, Key::Escape), RemoteNav::Back);
        assert_eq!(remote_page_nav(0, &on, Key::Quit), RemoteNav::Quit);
    }

    /// A page opened from the remote menu must have host state for
    /// it. Both new pages shipped without that: the token page drew a
    /// blank credential and the sessions page said `none open`, so no
    /// real session could be revoked. The rows and the frame agree
    /// HERE, once, rather than in two places that can drift.
    #[test]
    fn every_page_a_remote_row_opens_reads_server_admin() {
        for on in [false, true] {
            for a in remote_actions_for(on, true) {
                let Some(dest) = remote_destination(&a) else {
                    continue;
                };
                assert!(
                    reads_server_admin(dest),
                    "{a:?} opens {dest:?}, which would be drawn with no host data"
                );
            }
        }
        // And the page they are opened FROM reads it too.
        assert!(reads_server_admin(Mode::RemotePage { sel: 0 }));
        // Other pages do not fetch host administration state.
        assert!(!reads_server_admin(Mode::LogScroll));
        assert!(!reads_server_admin(Mode::AgentDetail { idx: 0, sel: 0 }));
        // The rows that ACT rather than navigate open nothing.
        assert_eq!(remote_destination(&RemoteAction::Switch), None);
        assert_eq!(remote_destination(&RemoteAction::Open), None);
        assert_eq!(remote_destination(&RemoteAction::Phone), None);
    }

    /// A session ends on Backspace and never on Enter: it must not go
    /// because someone pressed the key that means "go".
    #[test]
    fn a_session_is_revoked_only_by_backspace() {
        assert_eq!(sessions_page_nav(1, 3, Key::Delete), SessionsNav::Revoke(1));
        assert_eq!(sessions_page_nav(1, 3, Key::Enter), SessionsNav::None);
        // Past the end — a list that shrank under the cursor.
        assert_eq!(sessions_page_nav(3, 3, Key::Delete), SessionsNav::None);
        assert_eq!(sessions_page_nav(0, 0, Key::Delete), SessionsNav::None);
        assert_eq!(
            sessions_page_nav(0, 3, Key::Down),
            SessionsNav::MoveCursor(1)
        );
        assert_eq!(sessions_page_nav(0, 3, Key::Escape), SessionsNav::Back);
    }

    /// Rotating is destructive and the page is one row, so both Enter
    /// and the row's own key do it.
    #[test]
    fn the_token_page_rotates_and_backs_out() {
        assert_eq!(token_page_nav(Key::Enter), TokenNav::Rotate);
        assert_eq!(token_page_nav(Key::Char(b'x')), TokenNav::Rotate);
        assert_eq!(token_page_nav(Key::Escape), TokenNav::Back);
        assert_eq!(token_page_nav(Key::Left), TokenNav::Back);
        assert_eq!(token_page_nav(Key::Quit), TokenNav::Quit);
        // The credential can outgrow a pane, so the page scrolls. The
        // step is a DELTA: the loop clamps it against what the last
        // render reported, so Down at the bottom cannot pile up
        // invisible overscroll for Up to spend.
        assert_eq!(token_page_nav(Key::Down), TokenNav::Scroll(1));
        assert_eq!(token_page_nav(Key::Up), TokenNav::Scroll(-1));
        assert_eq!(token_page_nav(Key::PageDown), TokenNav::Scroll(10));
        assert_eq!(token_page_nav(Key::PageUp), TokenNav::Scroll(-10));
        assert_eq!(token_page_nav(Key::Right), TokenNav::None);
    }

    /// Enter opens the WAIT, not the agent it hangs under — the two
    /// rows are adjacent and an off-by-one here opens the wrong page.
    #[test]
    fn enter_on_a_wait_row_opens_the_wait_not_its_agent() {
        let rows = panel_rows(2, &[1], 0, 0, false, 0, false);
        // [Agent(0), Agent(1), Wait(1), Add]
        assert_eq!(
            agent_panel_action(1, &rows, Key::Enter),
            PanelAction::OpenDetail(1)
        );
        assert_eq!(
            agent_panel_action(2, &rows, Key::Enter),
            PanelAction::OpenWait(1)
        );
        // And Space, the agent's inline auto-toggle, belongs to no
        // other row kind — a wait has no auto mode to flip.
        assert_eq!(
            agent_panel_action(1, &rows, Key::Space),
            PanelAction::ToggleAuto(1)
        );
        assert_eq!(agent_panel_action(2, &rows, Key::Space), PanelAction::None);
    }

    /// The agent index an action carries is the AGENT's, not the
    /// cursor's — they diverge as soon as a wait sits above.
    #[test]
    fn actions_carry_the_agent_index_not_the_cursor_position() {
        let rows = panel_rows(3, &[0], 0, 0, false, 0, false);
        // [Agent(0), Wait(0), Agent(1), Agent(2), Add]
        assert_eq!(
            agent_panel_action(3, &rows, Key::Enter),
            PanelAction::OpenDetail(2),
            "cursor 3 is agent 2"
        );
    }

    /// The kill row is offered only when the process can be
    /// identified; otherwise it is ABSENT, and the page explains
    /// rather than showing a control that cannot work.
    #[test]
    fn the_kill_row_is_absent_when_the_process_cannot_be_identified() {
        assert_eq!(wait_actions(true), vec![WaitAction::Kill, WaitAction::Back]);
        assert_eq!(wait_actions(false), vec![WaitAction::Back]);
        // Enter on the only row of a non-killable page backs out; it
        // can never reach the kill.
        assert_eq!(
            wait_page_nav(0, &wait_actions(false), Key::Enter),
            WaitNav::Back
        );
        assert_eq!(
            wait_page_nav(0, &wait_actions(true), Key::Enter),
            WaitNav::Kill
        );
        assert_eq!(
            wait_page_nav(0, &wait_actions(true), Key::Char(b'r')),
            WaitNav::Refresh
        );
        assert_eq!(
            wait_page_nav(0, &wait_actions(true), Key::Char(b'c')),
            WaitNav::FullCommand
        );
        assert_eq!(
            wait_page_nav(0, &wait_actions(true), Key::PageDown),
            WaitNav::Scroll(1)
        );
        assert_eq!(
            wait_page_nav(0, &wait_actions(true), Key::PageUp),
            WaitNav::Scroll(-1)
        );
    }

    /// A destructive default is never confirmed by Enter.
    #[test]
    fn the_kill_confirm_does_not_default_to_yes() {
        assert!(!ConfirmAction::KillAttended.default_yes());
        assert_eq!(
            confirm_decision(ConfirmAction::KillAttended, Key::Enter),
            Some(false)
        );
        assert_eq!(
            confirm_decision(ConfirmAction::KillAttended, Key::Escape),
            Some(false)
        );
    }

    #[test]
    fn agent_panel_action_routes_keys_by_row_and_role() {
        use crate::cli::teams_config::RosterRole;
        use clank_core::vocab::AutoMode;
        let agents = [
            agent_row("claude", RosterRole::Master, AutoMode::On),
            agent_row("codex", RosterRole::Commit, AutoMode::Off),
        ];
        // "+ add" row is index 2 (== agents.len()): Enter AND Space open
        // the picker.
        assert_eq!(
            agent_panel_action(
                2,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Enter
            ),
            PanelAction::OpenPicker
        );
        assert_eq!(
            agent_panel_action(
                2,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Space
            ),
            PanelAction::OpenPicker
        );
        // Agent rows: Enter opens the detail page; Space toggles auto.
        assert_eq!(
            agent_panel_action(
                1,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Enter
            ),
            PanelAction::OpenDetail(1)
        );
        assert_eq!(
            agent_panel_action(
                1,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Space
            ),
            PanelAction::ToggleAuto(1)
        );
        // DEL is no longer a panel action (removal lives on the detail page).
        assert_eq!(
            agent_panel_action(
                1,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Delete
            ),
            PanelAction::None
        );
        // Navigation: Down within the panel moves; Down at the +add row
        // (index 2 == agents.len()) crosses into the log; Tab/Esc leave;
        // q quits.
        assert_eq!(
            agent_panel_action(
                0,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Down
            ),
            PanelAction::MoveCursor(1)
        );
        assert_eq!(
            agent_panel_action(
                3,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Down
            ),
            PanelAction::EnterLog,
            "Down past the remote row, the last, flows into the log"
        );
        assert_eq!(
            agent_panel_action(
                0,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Up
            ),
            PanelAction::MoveCursor(0),
            "Up at the top stays put"
        );
        assert_eq!(
            agent_panel_action(
                1,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Focus
            ),
            PanelAction::LeaveFocus
        );
        assert_eq!(
            agent_panel_action(
                1,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Quit
            ),
            PanelAction::Quit
        );
    }

    /// The remote row sits under the agent list — after `+ add`,
    /// before the stash and queue — and the cursor crosses it. Enter
    /// on it opens its page and Space is the switch; `o` on it opens
    /// the URL, and on no other row means that.
    #[test]
    fn the_remote_row_is_under_the_agents_and_is_the_switch() {
        let rows = panel_rows(2, &[], 1, 1, false, 0, false);
        assert_eq!(
            rows,
            vec![
                PanelRow::Agent(0),
                PanelRow::Agent(1),
                PanelRow::Add,
                PanelRow::Remote,
                PanelRow::Stash(0),
                PanelRow::Queue(0),
            ]
        );
        let r = rows.iter().position(|x| *x == PanelRow::Remote).unwrap();
        assert_eq!(
            agent_panel_action(r, &rows, Key::Enter),
            PanelAction::OpenRemotePage
        );
        assert_eq!(
            agent_panel_action(r, &rows, Key::Space),
            PanelAction::ToggleRemote
        );
        assert_eq!(
            agent_panel_action(r, &rows, Key::Html),
            PanelAction::OpenRemote
        );
        assert_eq!(
            agent_panel_action(r, &rows, Key::Down),
            PanelAction::MoveCursor(r + 1),
            "the cursor crosses it"
        );
        assert_eq!(
            agent_panel_action(r - 1, &rows, Key::Down),
            PanelAction::MoveCursor(r)
        );
        assert_eq!(agent_panel_action(0, &rows, Key::Html), PanelAction::None);
        assert_eq!(
            agent_panel_action(r - 1, &rows, Key::Enter),
            PanelAction::OpenPicker,
            "+ add is still + add"
        );
    }

    #[test]
    fn agent_panel_action_routes_queue_rows() {
        use crate::cli::teams_config::RosterRole;
        use clank_core::vocab::AutoMode;
        let agents = [
            agent_row("claude", RosterRole::Master, AutoMode::On),
            agent_row("codex", RosterRole::Commit, AutoMode::Off),
        ];
        // Rows: 0-1 agents, 2 "+ add", 3 remote, 4-5 the two queue rows.
        let ql = 2;
        // Enter on a queue row opens its page; every other action lives
        // there, so `o`, `+`, `-` and Space are inert on the row
        // (a-queued-plan-has-a-page).
        assert_eq!(
            agent_panel_action(
                4,
                &panel_rows(agents.len(), &[], 0, ql, false, 0, false),
                Key::Enter
            ),
            PanelAction::OpenQueueItem(0)
        );
        for key in [Key::Html, Key::Plus, Key::Minus, Key::Space] {
            assert_eq!(
                agent_panel_action(
                    5,
                    &panel_rows(agents.len(), &[], 0, ql, false, 0, false),
                    key
                ),
                PanelAction::None,
                "{key:?} does nothing on a queue row"
            );
        }
        // `o` on an agent row is inert too.
        assert_eq!(
            agent_panel_action(
                1,
                &panel_rows(agents.len(), &[], 0, ql, false, 0, false),
                Key::Html
            ),
            PanelAction::None
        );
        // Down from the remote row now enters the queue, not the log;
        // Down from the LAST queue row crosses into the log.
        assert_eq!(
            agent_panel_action(
                3,
                &panel_rows(agents.len(), &[], 0, ql, false, 0, false),
                Key::Down
            ),
            PanelAction::MoveCursor(4)
        );
        assert_eq!(
            agent_panel_action(
                5,
                &panel_rows(agents.len(), &[], 0, ql, false, 0, false),
                Key::Down
            ),
            PanelAction::EnterLog
        );
        // With an empty queue, Down from the remote row still enters the log.
        assert_eq!(
            agent_panel_action(
                3,
                &panel_rows(agents.len(), &[], 0, 0, false, 0, false),
                Key::Down
            ),
            PanelAction::EnterLog
        );
    }

    #[test]
    fn agent_panel_action_routes_stash_rows_before_queue_rows() {
        use crate::cli::teams_config::RosterRole;
        use clank_core::vocab::AutoMode;
        let agents = [
            agent_row("claude", RosterRole::Master, AutoMode::On),
            agent_row("codex", RosterRole::Commit, AutoMode::Off),
        ];
        // Rows: 0-1 agents, 2 "+ add", 3 remote, 4 the stash row, 5 the
        // queue row.
        let (sl, ql) = (1, 1);
        assert_eq!(
            agent_panel_action(
                4,
                &panel_rows(agents.len(), &[], sl, ql, false, 0, false),
                Key::Enter
            ),
            PanelAction::OpenStashItem(0)
        );
        assert_eq!(
            agent_panel_action(
                4,
                &panel_rows(agents.len(), &[], sl, ql, false, 0, false),
                Key::Html
            ),
            PanelAction::OpenStashHtml(0)
        );
        // The queue row sits AFTER the stash segment.
        assert_eq!(
            agent_panel_action(
                5,
                &panel_rows(agents.len(), &[], sl, ql, false, 0, false),
                Key::Enter
            ),
            PanelAction::OpenQueueItem(0)
        );
        // +/- are queue-only; inert on a stash row.
        assert_eq!(
            agent_panel_action(
                4,
                &panel_rows(agents.len(), &[], sl, ql, false, 0, false),
                Key::Plus
            ),
            PanelAction::None
        );
        // Down from the LAST row (the queue row) crosses into the log.
        assert_eq!(
            agent_panel_action(
                5,
                &panel_rows(agents.len(), &[], sl, ql, false, 0, false),
                Key::Down
            ),
            PanelAction::EnterLog
        );
    }

    /// Agent rows, with an attendance on each index in `attending`.
    fn rows_for(labels: &[&str], attending: &[usize]) -> Vec<crate::cli::status::AgentAutoRow> {
        labels
            .iter()
            .enumerate()
            .map(|(i, l)| crate::cli::status::AgentAutoRow {
                label: l.to_string(),
                role: crate::cli::teams_config::RosterRole::Commit,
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

                attending: attending
                    .contains(&i)
                    .then(|| crate::cli::agent_state::Attended {
                        expect: None,
                        task: format!("t{i}"),
                        desc: None,
                        pid: None,
                        token: None,
                        at: "2026-08-20T14:51:09Z".to_string(),
                        declared: false,
                        check_in: None,
                        unqualified: None,
                        rests_on: None,
                    })
                    .into_iter()
                    .collect(),
                unreadable: None,
                start: None,
                r#loop: Default::default(),
            })
            .collect()
    }

    /// A replacement attendance under the same agent is a DIFFERENT
    /// wait. The cursor falls back to the agent rather than landing on
    /// something the user never selected — the anchor carries the full
    /// instance for exactly this.
    #[test]
    fn a_replaced_attendance_does_not_inherit_the_wait_cursor() {
        let before = rows_for(&["claude", "codex"], &[1]);
        let rows = panel_rows(2, &[1], 0, 0, false, 0, false); // [A0, A1, W1, Add]
        let anchor = capture_anchor(2, &rows, &before, &[], &[], &[]);

        // Same agent, still attending — but a new instance.
        let mut after = rows_for(&["claude", "codex"], &[1]);
        after[1].attending[0].at = "2026-08-24T09:00:00Z".to_string();
        assert_eq!(
            rebind_anchor(&anchor, &rows, &after, &[], &[], &[]),
            1,
            "falls back to its agent, not onto the replacement"
        );

        // Unchanged instance keeps the wait row.
        assert_eq!(rebind_anchor(&anchor, &rows, &before, &[], &[], &[]), 2);
    }

    /// A refresh moves rows. The cursor follows what it was ON, by
    /// identity — the old arithmetic could not see a wait row at all,
    /// so a wait appearing above a stash or queue selection silently
    /// retargeted it.
    #[test]
    fn the_cursor_follows_its_row_across_a_refresh_that_moves_everything() {
        let labels = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let agents = rows_for(&["claude", "codex"], &[]);
        let stash = labels(&["s1"]);
        let queue = labels(&["q1", "q2"]);

        // No waits: [A0, A1, Add, R, S0, Q0, Q1]
        let before = panel_rows(2, &[], 1, 2, false, 0, false);
        let anchor = capture_anchor(5, &before, &agents, &stash, &queue, &[]);
        assert_eq!(anchor, PanelAnchor::Queue("q1".to_string()));

        // A wait appears above everything: [A0, W0, A1, Add, R, S0, Q0, Q1]
        let after = panel_rows(2, &[0], 1, 2, false, 0, false);
        assert_eq!(
            rebind_anchor(&anchor, &after, &agents, &stash, &queue, &[]),
            6,
            "the queue row moved down by the wait; the cursor moved with it"
        );

        // The stash row too.
        let anchor = capture_anchor(4, &before, &agents, &stash, &queue, &[]);
        assert_eq!(anchor, PanelAnchor::Stash("s1".to_string()));
        assert_eq!(
            rebind_anchor(&anchor, &after, &agents, &stash, &queue, &[]),
            5
        );

        // And the remote row, by its own name.
        let anchor = capture_anchor(3, &before, &agents, &stash, &queue, &[]);
        assert_eq!(anchor, PanelAnchor::Remote);
        assert_eq!(
            rebind_anchor(&anchor, &after, &agents, &stash, &queue, &[]),
            4
        );

        // And an agent below the new wait.
        let anchor = capture_anchor(1, &before, &agents, &stash, &queue, &[]);
        assert_eq!(anchor, PanelAnchor::Agent("codex".to_string()));
        assert_eq!(
            rebind_anchor(&anchor, &after, &agents, &stash, &queue, &[]),
            2
        );
    }

    /// A queue item that is renamed or re-sorted under the cursor is
    /// still followed — the refresh is often self-inflicted by a
    /// reprioritise.
    #[test]
    fn a_reordered_queue_item_keeps_the_cursor() {
        let agents = rows_for(&["claude", "codex"], &[]);
        let queue = vec!["a".to_string(), "b".to_string()];
        let rows = panel_rows(2, &[], 0, 2, false, 0, false);
        let anchor = capture_anchor(5, &rows, &agents, &[], &queue, &[]);
        assert_eq!(anchor, PanelAnchor::Queue("b".to_string()));

        let resorted = vec!["b".to_string(), "a".to_string()];
        assert_eq!(
            rebind_anchor(&anchor, &rows, &agents, &[], &resorted, &[]),
            4,
            "follows the item, not the slot"
        );

        // Gone entirely → the add row.
        let without = vec!["a".to_string()];
        let shorter = panel_rows(2, &[], 0, 1, false, 0, false);
        assert_eq!(
            rebind_anchor(&anchor, &shorter, &agents, &[], &without, &[]),
            add_row_index(&shorter)
        );
    }

    /// A wait that stops being drawable drops to the AGENT it hung
    /// under, not to "+ add": the agent is still there, and it is
    /// where the user was already looking.
    #[test]
    fn a_vanished_wait_falls_back_to_its_own_agent() {
        let agents = rows_for(&["claude", "codex"], &[1]);
        let with = panel_rows(2, &[1], 0, 0, false, 0, false); // [A0, A1, W1, Add]
        let anchor = capture_anchor(2, &with, &agents, &[], &[], &[]);
        assert_eq!(
            anchor,
            PanelAnchor::Wait {
                label: "codex".to_string(),
                task: "t1".to_string(),
                at: "2026-08-20T14:51:09Z".to_string(),
            }
        );

        let without = panel_rows(2, &[], 0, 0, false, 0, false); // [A0, A1, Add]
        let no_wait = rows_for(&["claude", "codex"], &[]);
        assert_eq!(
            rebind_anchor(&anchor, &without, &no_wait, &[], &[], &[]),
            1,
            "its agent, not the add row"
        );

        // The agent left too → the add row.
        let solo = rows_for(&["claude"], &[]);
        let rows = panel_rows(1, &[], 0, 0, false, 0, false);
        assert_eq!(
            rebind_anchor(&anchor, &rows, &solo, &[], &[], &[]),
            add_row_index(&rows)
        );
    }

    #[test]
    fn doc_nav_scrolls_or_backs_out() {
        assert_eq!(doc_nav(Key::Down, 10), DocNav::Scroll(1));
        assert_eq!(doc_nav(Key::Up, 10), DocNav::Scroll(-1));
        assert_eq!(doc_nav(Key::PageDown, 10), DocNav::Scroll(10));
        assert_eq!(doc_nav(Key::Space, 10), DocNav::Scroll(10));
        assert_eq!(doc_nav(Key::PageUp, 10), DocNav::Scroll(-10));
        // Read-only overlay: Esc / Enter / q / ← all dismiss to the log.
        assert_eq!(doc_nav(Key::Escape, 10), DocNav::Back);
        assert_eq!(doc_nav(Key::Enter, 10), DocNav::Back);
        assert_eq!(doc_nav(Key::Quit, 10), DocNav::Back);
        assert_eq!(doc_nav(Key::Left, 10), DocNav::Back);
        // `y` yanks the overlay's text to the clipboard.
        assert_eq!(doc_nav(Key::Yes, 10), DocNav::Copy);
        // Unmapped keys do nothing.
        assert_eq!(doc_nav(Key::Char(b'z'), 10), DocNav::None);
    }

    #[test]
    fn parse_keys_maps_o_to_html() {
        assert_eq!(parse_keys(b"o"), vec![Key::Html]);
    }
}
