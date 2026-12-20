//! The feed: what the page is told, and how a browser that arrives
//! late is told all of it.
//!
//! A subscription child emits each pane's viewport when it starts
//! and then only when the pane changes, so a stream alone shows a
//! late browser blank panes until the agent next prints. This keeps
//! the LATEST of everything and hands each connection that state
//! before the live stream — in the one order that cannot lose an
//! update between the two (see [`Feed::bridge_connect`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use super::transcript::{Body, Turn};
use crate::cli::open_zellij::PaneMeta;

/// Turns retained per agent — the last few screens, not the history.
pub(crate) const TURNS_KEPT: usize = 200;

/// One agent's transcript window, scoped to the session it came from
/// and the generation of the read: a turn from another session or an
/// earlier read of the file is not this window's.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct AgentTurns {
    pub(crate) session: String,
    pub(crate) generation: u32,
    pub(crate) turns: Vec<Turn>,
    /// Which tail may write this window. A stop flag cannot stop a
    /// thread already inside a read from publishing afterwards, and a
    /// stale RESET would replace the window a newer tail just built —
    /// after which every real turn is refused as stale. So each tail
    /// is issued a token when it is started, the window records the
    /// current one, and every publication, resets included, must
    /// carry it (codex on 056a342). Never sent to the page.
    #[serde(skip)]
    pub(crate) owner: u64,
}

impl AgentTurns {
    /// Replace the turn with this id, or append it; the window stays
    /// bounded from the front.
    fn upsert(&mut self, turn: Turn) {
        match self.turns.iter_mut().find(|t| t.id == turn.id) {
            Some(slot) => *slot = turn,
            None => self.turns.push(turn),
        }
        if self.turns.len() > TURNS_KEPT {
            let drop = self.turns.len() - TURNS_KEPT;
            self.turns.drain(..drop);
        }
    }
}

/// One line of `zellij subscribe --format json`. Five fields on the
/// wire; every one optional here except the kind, so a zellij that
/// adds a field or an event does not kill the feed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct SubscribeEvent {
    pub(crate) event: String,
    #[serde(default)]
    pub(crate) pane_id: Option<String>,
    #[serde(default)]
    pub(crate) viewport: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) scrollback: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) is_initial: bool,
}

/// What a terminal is told so that it SHOWS `viewport` and nothing
/// else. Home, then every line followed by erase-to-end-of-line — a
/// row that got shorter, or empty, must not keep the tail of what
/// was there — then erase-below for rows the viewport no longer has.
/// Built here rather than in the page so the property is a test:
/// `["long content"]` repainted as `["short"]` reads `short`, not
/// `shortcontent` (codex on 56d1e6a, reproduced in a real xterm).
pub(crate) fn repaint(viewport: &[String]) -> String {
    let mut out = String::from("\x1b[H");
    for (i, line) in viewport.iter().enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        out.push_str(line);
        out.push_str("\x1b[K");
    }
    out.push_str("\x1b[J");
    out
}

fn browser_frame(event: &str, data: &serde_json::Value) -> clank_web::service::BrowserFrame {
    clank_web::service::BrowserFrame::new(event, data.clone())
}

#[cfg(test)]
fn sse_frame(event: &str, data: &serde_json::Value) -> String {
    browser_frame(event, data).to_sse()
}

/// Everything a browser needs to draw the page from nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Retained {
    /// The status event's data as last published.
    pub(crate) status: Option<serde_json::Value>,
    pub(crate) panes: Vec<PaneMeta>,
    /// Why the panes' updates stopped, while their subscription is not
    /// restarted.
    pub(crate) stalled: Option<String>,
    /// The latest full viewport per pane id.
    pub(crate) viewports: BTreeMap<String, Vec<String>>,
    /// Panes the child reported closed; a listing that drops them
    /// clears them.
    pub(crate) closed: BTreeSet<String>,
    /// Each agent's transcript window, by label.
    pub(crate) turns: BTreeMap<String, AgentTurns>,
    pub(crate) questions: BTreeMap<String, super::native_questions::Window>,
    /// The subscription whose frames are accepted; older ones' are not.
    pub(crate) generation: u64,
    /// Per pane, bumped whenever its retained viewport changes.
    pub(crate) revisions: BTreeMap<String, u64>,
    /// Per pane, when the bridge last took or confirmed its viewport:
    /// what `age_ms` counts from. A lower bound, never proof.
    pub(crate) taken: BTreeMap<String, std::time::Instant>,
}

impl Retained {
    /// The frames that reconstruct this state, in the order the page
    /// wants them: the table first (so viewports have terms to land
    /// in), then status, then every viewport.
    pub(crate) fn frames(&self) -> Vec<clank_web::service::BrowserFrame> {
        let mut out = vec![browser_frame(
            "panes",
            &panes_data(&self.panes, &self.closed, self.stalled.as_deref()),
        )];
        if let Some(status) = &self.status {
            out.push(browser_frame("status", status));
        }
        // A `turns` frame REPLACES the agent's window on the page, so a
        // replay is never a duplicate — unlike a turn, which is why
        // viewports may be replayed as-is and turns may not.
        for (agent, window) in &self.turns {
            out.push(turns_frame(agent, window));
        }
        out.push(browser_frame(
            "questions",
            &serde_json::json!({"agents":self.questions}),
        ));
        for (id, viewport) in &self.viewports {
            out.push(self.pane_frame(id, viewport));
        }
        out
    }

    fn pane_frame(&self, id: &str, viewport: &[String]) -> clank_web::service::BrowserFrame {
        let age = self
            .taken
            .get(id)
            .map(|at| at.elapsed().as_millis() as u64)
            .unwrap_or(0);
        pane_frame(
            id,
            viewport,
            self.revisions.get(id).copied().unwrap_or(0),
            age,
        )
    }

    fn freshness_view(&self) -> super::freshness::Retained {
        super::freshness::Retained {
            generation: self.generation,
            revisions: self.revisions.clone(),
            viewports: self.viewports.clone(),
            live: self
                .panes
                .iter()
                .filter(|p| !p.exited && !self.closed.contains(&p.id))
                .map(|p| p.id.clone())
                .collect(),
        }
    }

    /// Replace `id`'s viewport with content the bridge just took.
    fn take(&mut self, id: String, viewport: Vec<String>) -> clank_web::service::BrowserFrame {
        if self.viewports.get(&id) != Some(&viewport) {
            *self.revisions.entry(id.clone()).or_default() += 1;
        }
        self.taken.insert(id.clone(), std::time::Instant::now());
        self.viewports.insert(id.clone(), viewport);
        self.pane_frame(&id, &self.viewports[&id])
    }
}

/// A pane frame is CONTENT only. Whether the pane is open is the
/// table's to say (`panes` frames), never a viewport's: a retained
/// viewport replayed to a late browser must not reopen a pane the
/// table just said was closed (codex on 56d1e6a).
fn pane_frame(
    id: &str,
    viewport: &[String],
    revision: u64,
    age_ms: u64,
) -> clank_web::service::BrowserFrame {
    browser_frame(
        "pane",
        &serde_json::json!({
            "pane_id": id,
            "screen": repaint(viewport),
            "revision": revision,
            "age_ms": age_ms,
        }),
    )
}

fn turns_frame(agent: &str, window: &AgentTurns) -> clank_web::service::BrowserFrame {
    browser_frame(
        "turns",
        &serde_json::json!({
            "agent": agent,
            "session": window.session,
            "generation": window.generation,
            "turns": window.turns,
        }),
    )
}

fn turn_frame(
    agent: &str,
    session: &str,
    generation: u32,
    turn: &Turn,
) -> clank_web::service::BrowserFrame {
    browser_frame(
        "turn",
        &serde_json::json!({
            "agent": agent,
            "session": session,
            "generation": generation,
            "turn": turn,
        }),
    )
}

fn panes_data(
    panes: &[PaneMeta],
    closed: &BTreeSet<String>,
    stalled: Option<&str>,
) -> serde_json::Value {
    let mut data = serde_json::json!({
        "panes": panes,
        "closed": closed.iter().collect::<Vec<_>>(),
    });
    if let Some(why) = stalled {
        data["stalled"] = why.into();
    }
    data
}

/// What a fresh listing changed, decided against the retained table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TableChange {
    Unchanged,
    /// Same panes, different facts — a resize, an exit. The page is
    /// told; the subscription stands.
    Meta,
    /// A different SET of panes: the subscription names panes, so it
    /// must be restarted with the new set.
    Membership,
}

/// Compare two tables. Membership is the set of ids; everything
/// else is meta.
pub(crate) fn diff_table(old: &[PaneMeta], new: &[PaneMeta]) -> TableChange {
    let ids = |t: &[PaneMeta]| t.iter().map(|p| p.id.clone()).collect::<BTreeSet<_>>();
    if ids(old) != ids(new) {
        return TableChange::Membership;
    }
    if old != new {
        return TableChange::Meta;
    }
    TableChange::Unchanged
}

/// The retained state and the live stream, together.
#[derive(Clone)]
pub(crate) struct Feed {
    state: Arc<Mutex<Retained>>,
    bridge_tx: broadcast::Sender<clank_web::bridge::Update>,
    bridge_sequence: Arc<AtomicU64>,
    /// Asks the pane supervisor to list the panes again: zellij has no
    /// layout event, so each thing that can change the set says so here.
    relist: Arc<tokio::sync::Notify>,
    /// Told what the feed learns of panes and records, after it is retained.
    watch: Arc<std::sync::OnceLock<Watch>>,
}

/// What the feed learns, as [`Feed::watch`] is told it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Seen<'a> {
    /// A pane's viewport arrived.
    Viewport(&'a str, &'a [String]),
    /// The pane table, or which panes are closed, changed.
    Panes,
    /// Pane updates stopped (`true`) or go on again (`false`).
    Stalled(bool),
    /// An agent's record changed, for the session the feed follows.
    Record { agent: &'a str, session: &'a str },
}

pub(crate) type Watch = Arc<dyn Fn(Seen<'_>) + Send + Sync>;

impl Feed {
    pub(crate) fn question_window(&self, agent: &str) -> Option<super::native_questions::Window> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .questions
            .get(agent)
            .cloned()
    }
    /// Claims/removals and native deltas share the retained-image lock. A late
    /// native owner cannot recreate a removed or rebound agent's window.
    pub(crate) fn question_claim(
        &self,
        agent: &str,
        window: Option<super::native_questions::Window>,
    ) {
        self.publish(|state| {
            match window {
                Some(window) => {
                    state.questions.insert(agent.into(), window);
                }
                None => {
                    state.questions.remove(agent);
                }
            }
            vec![browser_frame(
                "questions",
                &serde_json::json!({"agents":state.questions}),
            )]
        });
    }
    /// Invalidation belongs to an exact generation, including provider swaps.
    /// Check and removal share the retained-state lock.
    pub(crate) fn question_release(&self, agent: &str, owner: &str) {
        self.publish(|state| {
            if !state.questions.get(agent).is_some_and(|w| w.owner == owner) {
                return vec![];
            }
            state.questions.remove(agent);
            vec![browser_frame(
                "questions",
                &serde_json::json!({"agents":state.questions}),
            )]
        });
    }
    pub(crate) fn question_update(
        &self,
        agent: &str,
        owner: &str,
        apply: impl FnOnce(&mut super::native_questions::Window),
    ) {
        self.publish(|state| {
            let Some(window) = state.questions.get_mut(agent).filter(|w| w.owner == owner) else {
                return vec![];
            };
            let before = window.clone();
            apply(window);
            if *window == before {
                return vec![];
            }
            vec![browser_frame(
                "questions",
                &serde_json::json!({"agents":state.questions}),
            )]
        });
    }
    /// The latest pane table the page and its actions both use. The
    /// reconciler checks again before any reopen changes the layout.
    pub(crate) fn has_live_pane(&self, label: &str) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .panes
            .iter()
            .any(|p| p.label == label && !p.exited && !state.closed.contains(&p.id))
    }
    /// A slow connector is resynced from retained state after two
    /// outstanding updates; browsers subscribe to the host's copy.
    pub(crate) fn new() -> Self {
        // Keep two live deltas; a slow connector replaces its backlog with
        // an atomic retained image instead of accumulating old updates.
        let (bridge_tx, _) = broadcast::channel(2);
        Self {
            state: Arc::new(Mutex::new(Retained::default())),
            bridge_tx,
            bridge_sequence: Arc::new(AtomicU64::new(0)),
            relist: Default::default(),
            watch: Default::default(),
        }
    }

    /// Have `watch` told what the feed learns from now on. Set once,
    /// before the first subscription; a second watch is refused.
    pub(crate) fn watch(&self, watch: Watch) -> bool {
        self.watch.set(watch).is_ok()
    }

    fn tell(&self, seen: Seen<'_>) {
        if let Some(watch) = self.watch.get() {
            watch(seen);
        }
    }

    /// `agent`'s record for `session` changed.
    pub(crate) fn record_changed(&self, agent: &str, session: &str) {
        self.tell(Seen::Record { agent, session });
    }

    /// The agent `pane` belongs to in the latest pane table.
    pub(crate) fn pane_label(&self, pane: &str) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .panes
            .iter()
            .find(|p| p.id == pane && !p.exited && !state.closed.contains(&p.id))
            .map(|p| p.label.clone())
    }

    /// The panes may have changed: the supervisor lists them again.
    pub(crate) fn relist(&self) {
        self.relist.notify_one();
    }

    /// Until something asks for a listing.
    pub(crate) async fn relist_asked(&self) {
        self.relist.notified().await;
    }

    /// Change the state and broadcast what changed, under one lock.
    ///
    /// The lock is held across the send on purpose: it is what makes
    /// [`Self::bridge_connect`]'s order sufficient. A connection subscribes,
    /// then reads the state. Any publish that completes before its
    /// read is in the state it reads; any publish that completes
    /// after is in the receiver it already holds. Nothing falls
    /// between.
    fn publish(&self, apply: impl FnOnce(&mut Retained) -> Vec<clank_web::service::BrowserFrame>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let live = apply(&mut state);
        if live.is_empty() {
            return;
        }
        let sequence = self.bridge_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        if self.bridge_tx.receiver_count() > 0 {
            let delta = clank_web::service::BrowserDelta { live };
            let _ = self.bridge_tx.send(clank_web::bridge::Update {
                sequence,
                state: serde_json::to_value(delta).expect("browser delta serializes"),
            });
        }
    }

    /// Atomic replay plus future updates for the outbound repo connector.
    /// Subscribe first, then read under the same lock as `publish`; a
    /// publication is either in the image or in the receiver.
    pub(crate) fn bridge_connect(
        &self,
    ) -> (
        clank_web::bridge::Snapshot,
        broadcast::Receiver<clank_web::bridge::Update>,
    ) {
        let updates = self.bridge_tx.subscribe();
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let sequence = self.bridge_sequence.load(Ordering::Relaxed);
        let state = clank_web::service::BrowserFrames {
            replay: state.frames(),
            live: Vec::new(),
        };
        (
            clank_web::bridge::Snapshot {
                sequence,
                state: serde_json::to_value(state).expect("browser frames serialize"),
            },
            updates,
        )
    }

    pub(crate) fn status(&self, data: serde_json::Value) {
        self.publish(|s| {
            let frame = browser_frame("status", &data);
            s.status = Some(data);
            vec![frame]
        });
    }

    /// The pane table as last listed.
    pub(crate) fn table(&self) -> Vec<PaneMeta> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .panes
            .clone()
    }

    /// Start a new subscription generation; frames from any earlier one
    /// are dropped from now on.
    pub(crate) fn next_generation(&self) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.generation += 1;
        state.generation
    }

    /// A line from subscription `generation`; dropped if retired.
    pub(crate) fn event_in(&self, generation: u64, ev: SubscribeEvent) {
        self.event_at(Some(generation), ev);
    }

    /// What a verification sample is ordered against.
    pub(crate) fn freshness_view(&self) -> super::freshness::Retained {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.freshness_view()
    }

    /// Commit a finished verification sample as one transition: it is
    /// judged against the content current now, under the lock that also
    /// publishes its result, so no frame can land between the judgement
    /// and the publication. A proven stall publishes the sample and
    /// retires the stalled generation; the returned generation is the
    /// one its replacement subscription must use.
    pub(crate) fn commit_sample(
        &self,
        fresh: &mut super::freshness::Freshness,
        sampled: BTreeMap<String, Vec<String>>,
        now: std::time::Instant,
    ) -> Option<u64> {
        let mut replaced = None;
        self.publish(|s| {
            let out = fresh.done(sampled, &s.freshness_view(), now);
            let mut frames = Vec::new();
            if !out.stalled.is_empty() {
                for (id, viewport) in out.stalled {
                    if s.panes.iter().any(|p| p.id == id) {
                        frames.push(s.take(id, viewport));
                    }
                }
                s.generation += 1;
                replaced = Some(s.generation);
            }
            let at = std::time::Instant::now();
            for (request, pane, revision) in out.confirmed {
                if s.revisions.get(&pane) != Some(&revision) {
                    continue;
                }
                s.taken.insert(pane.clone(), at);
                frames.push(browser_frame(
                    "confirmed",
                    &serde_json::json!({
                        "tab": request.tab,
                        "id": request.id,
                        "pane_id": pane,
                        "revision": revision,
                    }),
                ));
            }
            frames
        });
        replaced
    }

    /// A subscription line. Unknown kinds are kept out of the way,
    /// not treated as errors.
    #[cfg(test)]
    pub(crate) fn event(&self, ev: SubscribeEvent) {
        self.event_at(None, ev);
    }

    /// A line from subscription `generation`, or from whatever is
    /// current when `None`. The generation is checked under the same
    /// lock that applies the line, so a retired reader can never write.
    fn event_at(&self, generation: Option<u64>, ev: SubscribeEvent) {
        let retired = |s: &Retained| generation.is_some_and(|g| g != s.generation);
        match ev.event.as_str() {
            "pane_update" => {
                let (Some(id), Some(viewport)) = (ev.pane_id, ev.viewport) else {
                    return;
                };
                let told = self.watch.get().map(|_| viewport.clone());
                let mut taken = false;
                self.publish(|s| {
                    if retired(s) {
                        return Vec::new();
                    }
                    taken = true;
                    let mut frames = Vec::new();
                    // Output means open. The TABLE says so, before the
                    // content arrives, because content never carries
                    // lifecycle.
                    if s.closed.remove(&id) {
                        frames.push(browser_frame(
                            "panes",
                            &panes_data(&s.panes, &s.closed, s.stalled.as_deref()),
                        ));
                    }
                    frames.push(s.take(id.clone(), viewport));
                    frames
                });
                if let (true, Some(viewport)) = (taken, told) {
                    self.tell(Seen::Viewport(&id, &viewport));
                }
            }
            "pane_closed" => {
                let Some(id) = ev.pane_id else {
                    return;
                };
                self.publish(|s| {
                    if retired(s) {
                        return Vec::new();
                    }
                    s.closed.insert(id);
                    vec![browser_frame(
                        "panes",
                        &panes_data(&s.panes, &s.closed, s.stalled.as_deref()),
                    )]
                });
                self.tell(Seen::Panes);
                self.relist();
            }
            _ => {}
        }
    }

    /// A fresh listing. Says what changed so the caller can restart
    /// the subscription when the set of panes did.
    /// Tell viewers why the panes' updates stopped, or that they go on.
    pub(crate) fn stalled(&self, why: Option<String>) {
        let stalled = why.is_some();
        let mut changed = false;
        self.publish(|s| {
            if s.stalled == why {
                return Vec::new();
            }
            changed = true;
            s.stalled = why;
            vec![browser_frame(
                "panes",
                &panes_data(&s.panes, &s.closed, s.stalled.as_deref()),
            )]
        });
        if changed {
            self.tell(Seen::Stalled(stalled));
        }
    }

    pub(crate) fn panes(&self, table: Vec<PaneMeta>) -> TableChange {
        let mut change = TableChange::Unchanged;
        self.publish(|s| {
            change = diff_table(&s.panes, &table);
            if change == TableChange::Unchanged {
                return Vec::new();
            }
            let ids: BTreeSet<String> = table.iter().map(|p| p.id.clone()).collect();
            s.viewports.retain(|id, _| ids.contains(id));
            s.revisions.retain(|id, _| ids.contains(id));
            s.taken.retain(|id, _| ids.contains(id));
            s.closed.retain(|id| ids.contains(id));
            s.panes = table;
            vec![browser_frame(
                "panes",
                &panes_data(&s.panes, &s.closed, s.stalled.as_deref()),
            )]
        });
        if change != TableChange::Unchanged {
            self.tell(Seen::Panes);
        }
        change
    }

    /// Scope `agent`'s window to `session` — nothing of it read yet —
    /// for the tail holding `owner`, and show that scope NOW. Called by
    /// whoever starts a tail, BEFORE it can publish: any tail with an
    /// earlier token is refused from here on, however far into a read
    /// it already was, and the page stops showing the old session the
    /// moment the binding moves, not when the new file finally opens
    /// (codex on eb143e7). No session is a scope too — a binding
    /// cleared, or moved to a harness that keeps no transcript.
    pub(crate) fn claim_turns(&self, agent: &str, owner: u64, session: Option<&str>) {
        self.publish(|s| {
            let window = AgentTurns {
                session: session.unwrap_or_default().to_string(),
                generation: 0,
                turns: Vec::new(),
                owner,
            };
            let frame = turns_frame(agent, &window);
            s.turns.insert(agent.to_string(), window);
            vec![frame]
        });
    }

    /// A transcript (re)read from its file: the agent's window becomes
    /// exactly these turns, under this session and generation — if
    /// the tail still owns the window.
    pub(crate) fn turns_reset(
        &self,
        agent: &str,
        owner: u64,
        session: &str,
        generation: u32,
        turns: Vec<Turn>,
    ) {
        self.publish(|s| {
            if s.turns.get(agent).is_none_or(|w| w.owner != owner) {
                return Vec::new();
            }
            let mut window = AgentTurns {
                session: session.to_string(),
                generation,
                turns: Vec::new(),
                owner,
            };
            for t in turns {
                window.upsert(t);
            }
            let frame = turns_frame(agent, &window);
            s.turns.insert(agent.to_string(), window);
            vec![frame]
        });
    }

    /// One turn appended to a transcript. Dropped unless it is from
    /// the tail that owns the window, for the session and generation
    /// the window holds.
    pub(crate) fn turn(&self, agent: &str, owner: u64, session: &str, generation: u32, turn: Turn) {
        self.publish(|s| {
            let Some(window) = s.turns.get_mut(agent) else {
                return Vec::new();
            };
            if window.owner != owner || window.session != session || window.generation != generation
            {
                return Vec::new();
            }
            let frame = turn_frame(agent, session, generation, &turn);
            window.upsert(turn);
            vec![frame]
        });
    }

    /// A tool's output, for the tool turn with this id: the turn is
    /// re-sent whole with its output attached — one id, one turn, so
    /// there is no separate attach message to arrive out of order.
    /// An id nobody has (a call older than the window) is nothing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tool_output(
        &self,
        agent: &str,
        owner: u64,
        session: &str,
        generation: u32,
        id: &str,
        output: String,
        images: Vec<crate::cli::web::transcript::Image>,
    ) {
        self.publish(|s| {
            let Some(window) = s.turns.get_mut(agent) else {
                return Vec::new();
            };
            if window.owner != owner || window.session != session || window.generation != generation
            {
                return Vec::new();
            }
            super::transcript::apply_tool_output(&mut window.turns, id, output, images)
                .into_iter()
                .map(|at| turn_frame(agent, session, generation, &window.turns[at]))
                .collect()
        });
    }

    /// The window as a transcript read again says it now is, under the
    /// same session and generation: only the turns that differ are
    /// sent, unless the page, applying them as it does, would not end
    /// up holding exactly this window — a turn gone, or the rest moved —
    /// and then the window is sent whole. Nothing changed sends nothing.
    pub(crate) fn turns_sync(
        &self,
        agent: &str,
        owner: u64,
        session: &str,
        generation: u32,
        turns: Vec<Turn>,
    ) {
        self.publish(|s| {
            let Some(window) = s.turns.get_mut(agent) else {
                return Vec::new();
            };
            if window.owner != owner || window.session != session || window.generation != generation
            {
                return Vec::new();
            }
            let mut now = AgentTurns {
                session: session.to_string(),
                generation,
                turns: Vec::new(),
                owner,
            };
            for t in turns {
                now.upsert(t);
            }
            let differ: Vec<&Turn> = now
                .turns
                .iter()
                .filter(|t| !window.turns.iter().any(|w| w.id == t.id && w == *t))
                .collect();
            let mut page = window.clone();
            for t in &differ {
                page.upsert((*t).clone());
            }
            let frames = if page.turns == now.turns {
                differ
                    .into_iter()
                    .map(|t| turn_frame(agent, session, generation, t))
                    .collect()
            } else {
                vec![turns_frame(agent, &now)]
            };
            *window = now;
            frames
        });
    }

    /// Drop the windows of agents no longer on the roster.
    pub(crate) fn forget_turns_except(&self, keep: &BTreeSet<String>) {
        self.publish(|s| {
            s.turns.retain(|agent, _| keep.contains(agent));
            Vec::new()
        });
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Retained {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn image(
        &self,
        ask: &clank_web::request::TranscriptImage,
    ) -> Option<super::transcript::Image> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let window = state.turns.get(&ask.agent)?;
        if window.session != ask.session || window.generation != ask.generation {
            return None;
        }
        let turn = window.turns.iter().find(|turn| turn.id == ask.turn)?;
        let image = match &turn.body {
            Body::Image { image } if ask.index == 0 => image,
            Body::Tool { images, .. } => images.get(ask.index)?,
            _ => return None,
        };
        (image.key == ask.key).then(|| image.clone())
    }

    pub(crate) fn image_keys(&self) -> std::collections::HashSet<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .turns
            .values()
            .flat_map(|window| window.turns.iter())
            .flat_map(|turn| match &turn.body {
                Body::Image { image } => std::slice::from_ref(image),
                Body::Tool { images, .. } => images.as_slice(),
                _ => &[],
            })
            .map(|image| image.key.clone())
            .collect()
    }
}

/// What the page holds of transcripts, and how a frame changes it —
/// the reducer the page's JavaScript mirrors line for line. Kept in
/// Rust so the duplicate-and-stale contract codex asked for is a
/// test here rather than a hope in a browser.
#[cfg(test)]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PageModel {
    pub(crate) agents: BTreeMap<String, AgentTurns>,
}

#[cfg(test)]
impl PageModel {
    /// One SSE frame as the browser receives it. Frames that are not
    /// about turns leave the model alone.
    pub(crate) fn apply(&mut self, frame: &str) {
        let mut event = "";
        let mut data = "";
        for line in frame.lines() {
            if let Some(e) = line.strip_prefix("event: ") {
                event = e;
            } else if let Some(d) = line.strip_prefix("data: ") {
                data = d;
            }
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
            return;
        };
        let field = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let generation = v.get("generation").and_then(|g| g.as_u64()).unwrap_or(0) as u32;
        match event {
            "turns" => {
                let Ok(turns) = serde_json::from_value::<Vec<Turn>>(
                    v.get("turns").cloned().unwrap_or_default(),
                ) else {
                    return;
                };
                self.agents.insert(
                    field("agent"),
                    AgentTurns {
                        session: field("session"),
                        generation,
                        turns,
                        // The token is the server's; a page has none.
                        owner: 0,
                    },
                );
            }
            "turn" => {
                let Some(window) = self.agents.get_mut(&field("agent")) else {
                    return;
                };
                if window.session != field("session") || window.generation != generation {
                    return;
                }
                let Ok(turn) =
                    serde_json::from_value::<Turn>(v.get("turn").cloned().unwrap_or_default())
                else {
                    return;
                };
                window.upsert(turn);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Frames {
        updates: broadcast::Receiver<clank_web::bridge::Update>,
        pending: VecDeque<String>,
    }

    impl Frames {
        fn try_recv(&mut self) -> Result<String, broadcast::error::TryRecvError> {
            if let Some(frame) = self.pending.pop_front() {
                return Ok(frame);
            }
            let update = self.updates.try_recv()?;
            let delta: clank_web::service::BrowserDelta =
                serde_json::from_value(update.state).expect("the shipping bridge delta");
            self.pending
                .extend(delta.live.into_iter().map(|frame| frame.to_sse()));
            self.pending
                .pop_front()
                .ok_or(broadcast::error::TryRecvError::Empty)
        }
    }

    fn test_connect(feed: &Feed) -> (Vec<String>, Frames) {
        let (snapshot, updates) = feed.bridge_connect();
        let image: clank_web::service::BrowserFrames =
            serde_json::from_value(snapshot.state).expect("the shipping bridge image");
        (
            image
                .replay
                .into_iter()
                .map(|frame| frame.to_sse())
                .collect(),
            Frames {
                updates,
                pending: VecDeque::new(),
            },
        )
    }

    fn test_snapshot(feed: &Feed) -> Vec<String> {
        test_connect(feed).0
    }

    const FIXTURE: &str = include_str!("fixtures/subscribe.jsonl");

    fn fixture_events() -> Vec<SubscribeEvent> {
        FIXTURE
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("a real line decodes"))
            .collect()
    }

    fn meta(id: &str, label: &str, columns: u16) -> PaneMeta {
        PaneMeta {
            id: id.into(),
            label: label.into(),
            columns,
            rows: 40,
            exited: false,
        }
    }

    /// The captured lines of zellij 0.45.0, decoded: an initial
    /// update, a later one, a close. The escapes survive intact —
    /// they are what the page renders.
    #[test]
    fn real_subscribe_lines_decode_with_their_escapes() {
        let evs = fixture_events();
        assert_eq!(evs.len(), 3);
        assert_eq!(evs[0].event, "pane_update");
        assert!(evs[0].is_initial);
        assert_eq!(evs[0].pane_id.as_deref(), Some("terminal_5"));
        let vp = evs[0].viewport.as_ref().unwrap();
        assert_eq!(vp.len(), 3);
        assert!(vp[1].contains("\x1b[38;2;"), "24-bit colour escapes kept");
        assert!(!evs[1].is_initial);
        assert_eq!(evs[2].event, "pane_closed");
        assert_eq!(evs[2].pane_id.as_deref(), Some("terminal_5"));
        assert!(evs[2].viewport.is_none());
    }

    /// A zellij that grows the protocol must not kill the feed: an
    /// unknown event decodes and is ignored, an extra field is
    /// tolerated.
    #[test]
    fn a_future_event_or_field_is_not_an_error() {
        let ev: SubscribeEvent =
            serde_json::from_str(r#"{"event":"pane_resized","pane_id":"terminal_5","cols":80}"#)
                .unwrap();
        assert_eq!(ev.event, "pane_resized");
        let feed = Feed::new();
        feed.event(ev);
        assert_eq!(feed.snapshot(), Retained::default(), "ignored, not stored");
    }

    /// One event is one frame, whatever the data holds: the JSON is
    /// compact, so a newline inside a string is escaped, never raw.
    #[test]
    fn an_event_is_one_frame() {
        let frame = sse_frame(
            "pane",
            &serde_json::json!({"viewport": ["a\nb", "\x1b[1mbold"]}),
        );
        assert!(frame.starts_with("event: pane\ndata: "));
        assert!(frame.ends_with("\n\n"));
        assert_eq!(frame.matches("\n\n").count(), 1, "exactly one frame end");
        assert!(frame.contains(r"a\nb"), "the newline is escaped: {frame:?}");
    }

    /// A browser that connects after the child's initial viewports
    /// went by receives every pane's current viewport and the
    /// status, before any live frame.
    fn line(screen: &str) -> SubscribeEvent {
        serde_json::from_value(serde_json::json!({"event":"pane_update","is_initial":false,
            "pane_id":"p","viewport":[screen],"scrollback":null}))
        .unwrap()
    }

    fn asked(f: &mut super::super::freshness::Freshness, at: std::time::Instant) {
        f.verify(
            super::super::freshness::RequestId {
                tab: "t".into(),
                id: "r".into(),
            },
            ["p".to_string()].into(),
            at,
        );
    }

    /// Newer live output that lands after a sample was taken but before
    /// it is committed wins: the commit judges against what is current.
    #[test]
    fn a_sample_overtaken_just_before_its_commit_publishes_nothing() {
        let feed = Feed::new();
        feed.panes(vec![meta("p", "codex", 80)]);
        let generation = feed.next_generation();
        feed.event_in(generation, line("a"));
        let mut fresh = super::super::freshness::Freshness::default();
        let t = std::time::Instant::now();
        asked(&mut fresh, t);
        fresh.tick(t, &feed.freshness_view()).unwrap();
        feed.event_in(generation, line("newer"));
        let replaced = feed.commit_sample(
            &mut fresh,
            [("p".to_string(), vec!["sampled".to_string()])].into(),
            t,
        );
        assert_eq!(replaced, None);
        assert_eq!(
            feed.freshness_view().viewports["p"],
            vec!["newer".to_string()]
        );
    }

    /// A frame landing while the confirming sample runs wins: the stall is
    /// judged against the revision current at commit, not at its start.
    #[test]
    fn a_frame_during_the_confirming_sample_voids_the_stall() {
        let feed = Feed::new();
        feed.panes(vec![meta("p", "codex", 80)]);
        let generation = feed.next_generation();
        feed.event_in(generation, line("a"));
        let mut fresh = super::super::freshness::Freshness::default();
        let t = std::time::Instant::now();
        asked(&mut fresh, t);
        fresh.tick(t, &feed.freshness_view()).unwrap();
        feed.commit_sample(
            &mut fresh,
            [("p".to_string(), vec!["b".to_string()])].into(),
            t,
        );
        let at = t + super::super::freshness::CONFIRM_AFTER;
        fresh.tick(at, &feed.freshness_view()).unwrap();
        feed.event_in(generation, line("newer"));
        let replaced = feed.commit_sample(
            &mut fresh,
            [("p".to_string(), vec!["c".to_string()])].into(),
            at,
        );
        assert_eq!(replaced, None);
        assert_eq!(
            feed.freshness_view().viewports["p"],
            vec!["newer".to_string()]
        );
    }

    /// A stall commit retires the stalled generation in the same step, so
    /// its reader's later frames are dropped.
    #[test]
    fn a_stall_commit_retires_the_stalled_reader() {
        let feed = Feed::new();
        feed.panes(vec![meta("p", "codex", 80)]);
        let stalled = feed.next_generation();
        feed.event_in(stalled, line("a"));
        let mut fresh = super::super::freshness::Freshness::default();
        let t = std::time::Instant::now();
        asked(&mut fresh, t);
        fresh.tick(t, &feed.freshness_view()).unwrap();
        feed.commit_sample(
            &mut fresh,
            [("p".to_string(), vec!["b".to_string()])].into(),
            t,
        );
        let at = t + super::super::freshness::CONFIRM_AFTER;
        fresh.tick(at, &feed.freshness_view()).unwrap();
        let replaced = feed.commit_sample(
            &mut fresh,
            [("p".to_string(), vec!["c".to_string()])].into(),
            at,
        );
        assert_eq!(replaced, Some(stalled + 1));
        feed.event_in(stalled, line("late"));
        assert_eq!(feed.freshness_view().viewports["p"], vec!["c".to_string()]);
    }

    /// A retired subscription's late frame cannot overwrite the current
    /// one's content.
    #[test]
    fn a_frame_from_a_retired_generation_is_dropped() {
        let feed = Feed::new();
        feed.panes(vec![meta("p", "codex", 80)]);
        let old = feed.next_generation();
        let ev = |screen: &str| -> SubscribeEvent {
            serde_json::from_value(serde_json::json!({"event":"pane_update","is_initial":false,
                "pane_id":"p","viewport":[screen],"scrollback":null}))
            .unwrap()
        };
        feed.event_in(old, ev("old"));
        let current = feed.next_generation();
        feed.event_in(current, ev("new"));
        feed.event_in(old, ev("late"));
        let v = feed.freshness_view();
        assert_eq!(v.viewports["p"], vec!["new".to_string()]);
        assert_eq!(v.revisions["p"], 2);
    }

    #[test]
    fn a_late_browser_receives_the_state_first() {
        let feed = Feed::new();
        feed.panes(vec![meta("terminal_5", "claude", 120)]);
        for ev in fixture_events().into_iter().take(1) {
            feed.event(ev);
        }
        feed.status(serde_json::json!({"lamp": "🔨 CLAUDE working"}));

        let (frames, _rx) = test_connect(&feed);
        assert_eq!(frames.len(), 4);
        assert!(frames[0].starts_with("event: panes\n"), "the table first");
        assert!(frames[1].starts_with("event: status\n"));
        assert!(frames[2].starts_with("event: questions\n"));
        assert!(
            frames[3].starts_with("event: pane\n") && frames[3].contains("terminal_5"),
            "then the viewport it would otherwise wait for: {}",
            &frames[3][..40]
        );
    }

    /// Reconnecting while the panes are QUIET is the same case with
    /// nothing live at all: the stream would give nothing, the state
    /// gives everything.
    #[test]
    fn reconnecting_while_quiet_is_not_blank() {
        let feed = Feed::new();
        feed.panes(vec![meta("terminal_5", "claude", 120)]);
        feed.event(fixture_events().remove(1));
        let (first, _) = test_connect(&feed);
        let (again, mut rx) = test_connect(&feed);
        assert_eq!(first, again, "the same full picture, nothing live");
        assert!(
            matches!(rx.try_recv(), Err(broadcast::error::TryRecvError::Empty)),
            "and nothing pending on the stream"
        );
    }

    #[test]
    fn bridge_image_and_updates_share_the_feed_order() {
        let feed = Feed::new();
        feed.panes(vec![meta("terminal_5", "claude", 120)]);
        let (snapshot, mut updates) = feed.bridge_connect();
        let initial: clank_web::service::BrowserFrames =
            serde_json::from_value(snapshot.state).unwrap();
        assert!(initial.replay[0].event == "panes");
        assert!(initial.live.is_empty());

        feed.status(serde_json::json!({"phase":"first"}));
        let first = updates.try_recv().unwrap();
        assert_eq!(first.sequence, snapshot.sequence + 1);
        let frames: clank_web::service::BrowserDelta = serde_json::from_value(first.state).unwrap();
        assert_eq!(frames.live.len(), 1);
        assert!(frames.live[0].data["phase"] == "first");

        feed.status(serde_json::json!({"phase":"second"}));
        let second = updates.try_recv().unwrap();
        assert_eq!(second.sequence, first.sequence + 1);
        let frames: clank_web::service::BrowserDelta =
            serde_json::from_value(second.state).unwrap();
        assert!(frames.live[0].data["phase"] == "second");

        for phase in ["third", "fourth", "fifth"] {
            feed.status(serde_json::json!({"phase":phase}));
        }
        assert!(matches!(
            updates.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));
        let (resynced, _) = feed.bridge_connect();
        assert_eq!(resynced.sequence, second.sequence + 3);
        let frames: clank_web::service::BrowserFrames =
            serde_json::from_value(resynced.state).unwrap();
        assert!(
            frames
                .replay
                .iter()
                .any(|frame| frame.data["phase"] == "fifth")
        );
    }

    /// The race the order exists for: a publish that lands between a
    /// connection's subscribe and its read is delivered — on the
    /// stream, or already in the state, never lost.
    #[test]
    fn a_publish_between_subscribe_and_read_is_delivered() {
        let feed = Feed::new();
        feed.panes(vec![meta("terminal_5", "claude", 120)]);
        // What the shipping bridge does, taken apart so a publish
        // can be put in the middle.
        let mut rx = Frames {
            updates: feed.bridge_tx.subscribe(),
            pending: VecDeque::new(),
        };
        feed.event(fixture_events().remove(0));
        let frames = test_snapshot(&feed);
        let live: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let saw_viewport = frames
            .iter()
            .chain(live.iter())
            .any(|f| f.starts_with("event: pane\n") && f.contains("terminal_5"));
        assert!(saw_viewport, "in the state, in the stream, or both");
    }

    /// The shipping bridge subscribes BEFORE it reads — proven by holding the
    /// state lock: a `bridge_connect` on another thread must register its
    /// receiver while still blocked on the read. Read-then-subscribe
    /// would block first and register nothing until the lock frees,
    /// and that is the window a publish falls through.
    #[test]
    fn bridge_connect_subscribes_before_it_reads() {
        let feed = Feed::new();
        let held = feed.state.lock().unwrap();
        let connecting = {
            let feed = feed.clone();
            std::thread::spawn(move || feed.bridge_connect())
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while feed.bridge_tx.receiver_count() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "bridge_connect never subscribed while the read was blocked"
            );
            std::thread::yield_now();
        }
        assert!(
            !connecting.is_finished(),
            "still blocked on the read, as it must be"
        );
        drop(held);
        let (snapshot, _rx) = connecting.join().unwrap();
        let frames: clank_web::service::BrowserFrames =
            serde_json::from_value(snapshot.state).unwrap();
        assert!(!frames.replay.is_empty());
    }

    /// A browser the broadcast reports as lagged is given the state
    /// again; every frame is a full repaint, so redundancy is safe.
    #[test]
    fn a_lagged_browser_is_resynced_from_state() {
        let feed = Feed::new();
        feed.panes(vec![meta("terminal_5", "claude", 120)]);
        let (_, mut rx) = test_connect(&feed);
        for _ in 0..5 {
            feed.event(fixture_events().remove(1));
        }
        assert!(matches!(
            rx.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));
        let frames = test_snapshot(&feed);
        assert!(frames.iter().any(|f| f.starts_with("event: pane\n")));
    }

    /// A pane that appears one listing AFTER the status change is
    /// picked up on that listing — and it is a membership change, so
    /// the subscription is restarted with it.
    #[test]
    fn a_pane_appearing_later_changes_membership() {
        let feed = Feed::new();
        assert_eq!(
            feed.panes(vec![meta("terminal_5", "claude", 120)]),
            TableChange::Membership
        );
        assert_eq!(
            feed.panes(vec![meta("terminal_5", "claude", 120)]),
            TableChange::Unchanged,
            "the listing that saw nothing new does nothing"
        );
        assert_eq!(
            feed.panes(vec![
                meta("terminal_5", "claude", 120),
                meta("terminal_9", "codex", 60)
            ]),
            TableChange::Membership
        );
    }

    #[test]
    fn reopen_availability_tracks_live_closed_and_departed_panes() {
        let feed = Feed::new();
        assert!(!feed.has_live_pane("codex"));
        feed.panes(vec![meta("terminal_5", "codex", 120)]);
        assert!(feed.has_live_pane("codex"));
        assert!(!feed.has_live_pane("grok"));
        feed.event(SubscribeEvent {
            event: "pane_closed".into(),
            pane_id: Some("terminal_5".into()),
            viewport: None,
            scrollback: None,
            is_initial: false,
        });
        assert!(!feed.has_live_pane("codex"));
        feed.panes(vec![meta("terminal_6", "codex", 120)]);
        assert!(feed.has_live_pane("codex"));
        feed.panes(Vec::new());
        assert!(!feed.has_live_pane("codex"));
    }

    /// Only the columns changed: the page is told so it can resize
    /// that term, and the subscription — which names panes, not
    /// sizes — stands.
    #[test]
    fn a_resize_alone_is_meta_not_membership() {
        let feed = Feed::new();
        feed.panes(vec![meta("terminal_5", "claude", 120)]);
        let (_, mut rx) = test_connect(&feed);
        assert_eq!(
            feed.panes(vec![meta("terminal_5", "claude", 80)]),
            TableChange::Meta
        );
        let frame = rx.try_recv().unwrap();
        assert!(frame.starts_with("event: panes\n") && frame.contains("\"columns\":80"));
    }

    /// The child's `pane_closed` marks the pane at once — ahead of any
    /// listing — as a TABLE frame, and a later update from the same
    /// pane reopens it the same way, before its content.
    #[test]
    fn a_close_from_the_child_lands_before_the_next_listing() {
        let feed = Feed::new();
        feed.panes(vec![meta("terminal_5", "claude", 120)]);
        let (_, mut rx) = test_connect(&feed);
        feed.event(fixture_events().remove(2));
        assert!(feed.snapshot().closed.contains("terminal_5"));
        let frame = rx.try_recv().unwrap();
        assert!(
            frame.starts_with("event: panes\n") && frame.contains("\"closed\":[\"terminal_5\"]"),
            "lifecycle is the table's: {frame}"
        );
        feed.event(fixture_events().remove(0));
        assert!(
            !feed.snapshot().closed.contains("terminal_5"),
            "output means open"
        );
        let reopened = rx.try_recv().unwrap();
        assert!(
            reopened.starts_with("event: panes\n") && reopened.contains("\"closed\":[]"),
            "the table says so first: {reopened}"
        );
        assert!(
            rx.try_recv().unwrap().starts_with("event: pane\n"),
            "then the content"
        );
    }

    /// A late browser after a close sees the pane CLOSED, even though
    /// its last viewport is replayed too: content frames carry no
    /// lifecycle, so nothing in the replay can reopen it (codex on
    /// 56d1e6a — a browser probe showed the overlay gone).
    #[test]
    fn a_replayed_viewport_cannot_reopen_a_closed_pane() {
        let feed = Feed::new();
        feed.panes(vec![meta("terminal_5", "claude", 120)]);
        feed.event(fixture_events().remove(0));
        feed.event(fixture_events().remove(2));
        let (frames, _) = test_connect(&feed);
        assert!(frames[0].contains("\"closed\":[\"terminal_5\"]"));
        let content: Vec<&String> = frames
            .iter()
            .filter(|f| f.starts_with("event: pane\n"))
            .collect();
        assert_eq!(content.len(), 1, "the viewport is still replayed");
        assert!(
            !content[0].contains("closed") && !content[0].contains("exited"),
            "and says nothing about lifecycle: {}",
            &content[0][..60]
        );
        assert!(
            !frames.iter().any(|f| f.starts_with("event: closed\n")),
            "there is no separate closed event to get out of order"
        );
    }

    /// Every row erases its own tail and the rows below are erased
    /// too: a shorter or empty line replaces what was there instead
    /// of overprinting it.
    #[test]
    fn a_repaint_erases_what_each_row_no_longer_has() {
        let screen = repaint(&["short".into(), "".into(), "end".into()]);
        assert_eq!(screen, "\x1b[Hshort\x1b[K\r\n\x1b[K\r\nend\x1b[K\x1b[J");
        assert_eq!(repaint(&[]), "\x1b[H\x1b[J", "no rows: a cleared screen");
        // The escapes a viewport already carries pass through untouched.
        let styled = repaint(&["\x1b[1mbold\x1b[m".into()]);
        assert!(styled.contains("\x1b[1mbold\x1b[m\x1b[K"));
    }

    fn say(id: &str, text: &str) -> Turn {
        Turn {
            id: id.into(),
            at: Some(1_000),
            who: super::super::transcript::Who::Agent,
            body: Body::prose(text.into()),
        }
    }

    fn call(id: &str) -> Turn {
        Turn {
            id: id.into(),
            at: Some(1_000),
            who: super::super::transcript::Who::Agent,
            body: Body::Tool {
                tasks: Vec::new(),
                question: None,
                name: "Bash".into(),
                input: "ls".into(),
                title: "ls".into(),
                detail: "ls".into(),
                output: None,
                images: vec![],
            },
        }
    }

    /// A tail whose window was handed to a newer tail cannot reset it
    /// — not even from a read it began before the handover — and its
    /// turns are refused too. Without this a stale reset would win,
    /// and every real turn after it would be dropped as stale.
    #[test]
    fn a_superseded_tail_cannot_reset_the_window() {
        let feed = Feed::new();
        feed.claim_turns("claude", 1, Some("s1"));
        feed.turns_reset("claude", 1, "s1", 1, vec![say("a", "one")]);
        feed.claim_turns("claude", 2, Some("s2"));
        feed.turns_reset("claude", 2, "s2", 1, vec![say("z", "new")]);
        // The old tail, late out of its read.
        feed.turns_reset("claude", 1, "s1", 2, vec![say("stale", "x")]);
        feed.turn("claude", 1, "s2", 1, say("sneak", "x"));
        let w = &feed.snapshot().turns["claude"];
        assert_eq!((w.session.as_str(), w.owner), ("s2", 2));
        assert_eq!(
            w.turns.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["z"]
        );
        // The current tail still can.
        feed.turn("claude", 2, "s2", 1, say("y", "more"));
        assert_eq!(feed.snapshot().turns["claude"].turns.len(), 2);
        // No claim, no window to reset into.
        feed.turns_reset("codex", 9, "s9", 1, vec![say("q", "x")]);
        assert!(!feed.snapshot().turns.contains_key("codex"));
    }

    /// A claim is itself a publication: the window becomes the new
    /// session's, empty, for everyone connected and everyone who
    /// connects after — the old conversation is gone from the page
    /// before the new file is so much as opened, and a binding with
    /// no transcript leaves nothing behind either. Only the claiming
    /// tail can then fill it.
    #[test]
    fn a_claim_shows_the_new_scope_before_anything_is_read() {
        let feed = Feed::new();
        feed.claim_turns("claude", 1, Some("s1"));
        feed.turns_reset("claude", 1, "s1", 1, vec![say("a", "one")]);
        let (_, mut rx) = test_connect(&feed);
        feed.claim_turns("claude", 2, Some("s2"));
        let mut page = PageModel::default();
        page.apply(&rx.try_recv().unwrap());
        assert_eq!(
            page.agents["claude"],
            AgentTurns {
                session: "s2".into(),
                generation: 0,
                turns: vec![],
                owner: 0
            }
        );
        let (snapshot, _) = test_connect(&feed);
        let mut fresh = PageModel::default();
        for f in &snapshot {
            fresh.apply(f);
        }
        assert_eq!(fresh.agents["claude"].session, "s2");
        assert!(fresh.agents["claude"].turns.is_empty());
        // The old tail, however late, cannot put s1 back.
        feed.turns_reset("claude", 1, "s1", 2, vec![say("stale", "x")]);
        assert_eq!(feed.snapshot().turns["claude"].session, "s2");
        feed.turns_reset("claude", 2, "s2", 1, vec![say("z", "new")]);
        page.apply(&rx.try_recv().unwrap());
        assert_eq!(page.agents["claude"].turns.len(), 1);

        feed.claim_turns("claude", 3, None);
        page.apply(&rx.try_recv().unwrap());
        assert_eq!(
            (
                page.agents["claude"].session.as_str(),
                page.agents["claude"].turns.len()
            ),
            ("", 0)
        );
        feed.turn("claude", 2, "s2", 1, say("late", "x"));
        assert!(feed.snapshot().turns["claude"].turns.is_empty());
    }

    /// The contract: a turn present in the retained window AND
    /// arriving live is ONE turn on the page — the handoff may deliver
    /// it twice, and the upsert by id absorbs that.
    #[test]
    fn a_turn_delivered_twice_is_one_turn_on_the_page() {
        let feed = Feed::new();
        feed.claim_turns("claude", 1, Some("s1"));
        feed.turns_reset("claude", 1, "s1", 1, vec![say("a", "one")]);
        let (snapshot, mut rx) = test_connect(&feed);
        feed.turn("claude", 1, "s1", 1, say("b", "two"));
        let mut page = PageModel::default();
        for f in &snapshot {
            page.apply(f);
        }
        // What the handoff can do: the same turn from the snapshot's
        // successor AND the stream.
        page.apply(
            &test_snapshot(&feed)
                .into_iter()
                .find(|f| f.starts_with("event: turns\n"))
                .unwrap(),
        );
        page.apply(&rx.try_recv().unwrap());
        let w = &page.agents["claude"];
        assert_eq!(
            w.turns.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    /// A reconnect's `turns` frame replaces the window rather than
    /// doubling it, and a lag resync is only ever redundant.
    #[test]
    fn a_reconnect_replaces_the_window() {
        let feed = Feed::new();
        feed.claim_turns("claude", 1, Some("s1"));
        feed.turns_reset("claude", 1, "s1", 1, vec![say("a", "one"), say("b", "two")]);
        let mut page = PageModel::default();
        for _ in 0..3 {
            for f in test_snapshot(&feed) {
                page.apply(&f);
            }
        }
        assert_eq!(page.agents["claude"].turns.len(), 2);
    }

    /// A tool's output re-sends the tool's turn whole and lands on
    /// the same id — no attach message, no ordering to get wrong.
    #[test]
    fn a_tools_output_lands_on_the_tools_own_turn() {
        let feed = Feed::new();
        feed.claim_turns("claude", 1, Some("s1"));
        feed.turns_reset("claude", 1, "s1", 1, vec![call("toolu_01")]);
        let (frames, mut rx) = test_connect(&feed);
        feed.tool_output("claude", 1, "s1", 1, "toolu_01", "ok".into(), vec![]);
        let mut page = PageModel::default();
        for f in frames {
            page.apply(&f);
        }
        page.apply(&rx.try_recv().unwrap());
        let w = &page.agents["claude"];
        assert_eq!(w.turns.len(), 1, "still one turn");
        assert!(matches!(&w.turns[0].body, Body::Tool { output: Some(o), .. } if o == "ok"));
        // An output for a call older than the window is nothing.
        feed.tool_output("claude", 1, "s1", 1, "toolu_ancient", "x".into(), vec![]);
        assert!(rx.try_recv().is_err());
    }

    /// What a watch is told: each change of a followed record, for its
    /// agent and session; a viewport; the pane table changing; a pane
    /// closing; and pane updates stopping.
    #[test]
    fn the_watch_is_told_records_viewports_and_pane_changes() {
        let told: Arc<Mutex<Vec<String>>> = Default::default();
        let feed = Feed::new();
        let into = told.clone();
        assert!(feed.watch(Arc::new(move |seen| {
            into.lock().unwrap().push(match seen {
                Seen::Viewport(pane, lines) => format!("viewport {pane} {}", lines.len()),
                Seen::Panes => "panes".into(),
                Seen::Stalled(s) => format!("stalled {s}"),
                Seen::Record { agent, session } => format!("record {agent} {session}"),
            });
        })));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript_full.jsonl");
        std::fs::write(&path, "").unwrap();
        feed.claim_turns("agy", 1, Some("s"));
        let mut follower = super::super::Follower::start(
            &feed,
            "agy",
            1,
            "s",
            clank_core::vocab::Tool::Agy,
            &path,
        )
        .unwrap();
        follower.refresh(&feed);
        feed.panes(vec![PaneMeta {
            id: "p".into(),
            label: "agy".into(),
            columns: 50,
            rows: 50,
            exited: false,
        }]);
        feed.event(SubscribeEvent {
            event: "pane_update".into(),
            pane_id: Some("p".into()),
            viewport: Some(vec!["a".into(), "b".into()]),
            scrollback: None,
            is_initial: false,
        });
        feed.event(SubscribeEvent {
            event: "pane_closed".into(),
            pane_id: Some("p".into()),
            viewport: None,
            scrollback: None,
            is_initial: false,
        });
        feed.stalled(Some("ended".into()));
        assert_eq!(
            *told.lock().unwrap(),
            [
                "record agy s",
                "record agy s",
                "panes",
                "viewport p 2",
                "panes",
                "stalled true"
            ]
        );
    }

    /// One agy transcript followed as the remote follows it, as a live
    /// page and as a page that connects afresh.
    struct AgyPage {
        dir: tempfile::TempDir,
        feed: Feed,
        follower: super::super::Follower,
        live: PageModel,
        frames: Frames,
    }

    impl AgyPage {
        fn path(&self) -> std::path::PathBuf {
            self.dir.path().join("transcript_full.jsonl")
        }

        fn open(records: &[String]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("transcript_full.jsonl");
            std::fs::write(&path, records.concat()).unwrap();
            let feed = Feed::new();
            feed.claim_turns("agy", 1, Some("s"));
            let follower = super::super::Follower::start(
                &feed,
                "agy",
                1,
                "s",
                clank_core::vocab::Tool::Agy,
                &path,
            )
            .unwrap();
            let (replay, frames) = test_connect(&feed);
            let mut live = PageModel::default();
            for f in replay {
                live.apply(&f);
            }
            Self {
                dir,
                feed,
                follower,
                live,
                frames,
            }
        }

        /// What one change to the file sends the page: how many frames.
        fn follow(&mut self) -> usize {
            self.follower.refresh(&self.feed);
            let mut sent = 0;
            while let Ok(f) = self.frames.try_recv() {
                self.live.apply(&f);
                sent += 1;
            }
            sent
        }

        fn append(&mut self, record: &str) {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(self.path())
                .unwrap()
                .write_all(record.as_bytes())
                .unwrap();
            self.follow();
        }

        /// What the page shows, live and on a fresh connection, which
        /// must agree.
        fn shown(&self) -> Vec<(String, String)> {
            let shown = |page: &PageModel| -> Vec<(String, String)> {
                page.agents["agy"]
                    .turns
                    .iter()
                    .map(|t| {
                        let said = match &t.body {
                            Body::Text { text, .. } => text.clone(),
                            Body::Thinking { text } => text.clone(),
                            Body::Tool { output, .. } => output.clone().unwrap_or_default(),
                            other => format!("{other:?}"),
                        };
                        (t.id.clone(), said)
                    })
                    .collect()
            };
            let mut fresh = PageModel::default();
            for f in test_snapshot(&self.feed) {
                fresh.apply(&f);
            }
            assert_eq!(shown(&self.live), shown(&fresh), "live and reconnected");
            shown(&self.live)
        }
    }

    fn agy_step(i: u64, kind: &str, status: &str, rest: serde_json::Value) -> String {
        let mut v = serde_json::json!({"step_index": i, "type": kind, "status": status,
            "created_at": "2026-12-13T05:14:21Z"});
        v.as_object_mut()
            .unwrap()
            .extend(rest.as_object().unwrap().clone());
        format!("{v}\n")
    }

    fn agy_calls(commands: &[&str]) -> serde_json::Value {
        serde_json::json!({"tool_calls": commands
            .iter()
            .map(|c| serde_json::json!({"name": "run_command", "args": {"CommandLine": c}}))
            .collect::<Vec<_>>()})
    }

    fn shows(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(id, said)| (id.to_string(), said.to_string()))
            .collect()
    }

    /// Synthetic: the recorded agy transcripts are final snapshots in
    /// which no step appears twice. Whatever agy records again, the page
    /// holds each step as its latest record has it — parts it no longer
    /// has gone, its calls as many as it now makes — and the output step
    /// after a call keeps its own record, so a call recorded again after
    /// its output still shows it.
    #[test]
    fn an_agy_step_recorded_again_is_its_latest_record_live_and_reread() {
        let mut planner = agy_calls(&["make"]);
        planner["content"] = "Plan".into();
        planner["thinking"] = "Hm".into();
        let records = [
            agy_step(
                0,
                "USER_INPUT",
                "DONE",
                serde_json::json!({"content": "<USER_REQUEST>\nbuild\n</USER_REQUEST>"}),
            ),
            agy_step(1, "PLANNER_RESPONSE", "RUNNING", planner),
            agy_step(
                2,
                "GENERIC",
                "RUNNING",
                serde_json::json!({"content": "started"}),
            ),
            agy_step(
                2,
                "GENERIC",
                "DONE",
                serde_json::json!({"content": "finished"}),
            ),
            agy_step(1, "PLANNER_RESPONSE", "DONE", agy_calls(&["make"])),
            agy_step(1, "PLANNER_RESPONSE", "DONE", agy_calls(&["make", "test"])),
            agy_step(1, "PLANNER_RESPONSE", "DONE", agy_calls(&["make"])),
            agy_step(
                3,
                "PLANNER_RESPONSE",
                "RUNNING",
                serde_json::json!({"content": "Bui"}),
            ),
            agy_step(
                3,
                "PLANNER_RESPONSE",
                "DONE",
                serde_json::json!({"content": "Built."}),
            ),
        ];
        let after = [
            shows(&[
                ("agy:0:user", "build"),
                ("agy:1:thinking", "Hm"),
                ("agy:1:text", "Plan"),
                ("agy:1:call:0", "started"),
            ]),
            shows(&[
                ("agy:0:user", "build"),
                ("agy:1:thinking", "Hm"),
                ("agy:1:text", "Plan"),
                ("agy:1:call:0", "finished"),
            ]),
            // The call recorded again after its output, without the
            // thinking and prose it had.
            shows(&[("agy:0:user", "build"), ("agy:1:call:0", "finished")]),
            // Two calls: the output is no longer one call's.
            shows(&[
                ("agy:0:user", "build"),
                ("agy:1:call:0", ""),
                ("agy:1:call:1", ""),
                ("agy:2:output", "finished"),
            ]),
            shows(&[("agy:0:user", "build"), ("agy:1:call:0", "finished")]),
            shows(&[
                ("agy:0:user", "build"),
                ("agy:1:call:0", "finished"),
                ("agy:3:text", "Bui"),
            ]),
            shows(&[
                ("agy:0:user", "build"),
                ("agy:1:call:0", "finished"),
                ("agy:3:text", "Built."),
            ]),
        ];
        let mut page = AgyPage::open(&records[..3]);
        assert_eq!(page.shown(), after[0], "appended: 3 records");
        for (n, want) in (4..=records.len()).zip(&after[1..]) {
            page.append(&records[n - 1]);
            assert_eq!(&page.shown(), want, "appended: {n} records");
        }
        assert_eq!(
            page.follow(),
            0,
            "a change that changes nothing sends nothing"
        );
        // The same histories read afresh, as a reconnect, a restart or a
        // replaced file reads them.
        for (n, want) in (3..=records.len()).zip(&after) {
            let page = AgyPage::open(&records[..n]);
            assert_eq!(&page.shown(), want, "read afresh: {n} records");
            let fresh = page.dir.path().join("fresh.jsonl");
            let mut replaced = AgyPage::open(&records[..1]);
            std::fs::write(&fresh, records[..n].concat()).unwrap();
            std::fs::rename(&fresh, replaced.path()).unwrap();
            replaced.follow();
            assert_eq!(&replaced.shown(), want, "renamed over: {n} records");
        }
    }

    /// Synthetic: a file rewritten in place keeps its inode, and a
    /// rewrite to the same length or longer passes the end a tail had
    /// read — a RUNNING partial reply rewritten as a longer DONE one
    /// is still read as its latest record, and so is one rewritten to
    /// exactly its own length.
    #[test]
    fn an_agy_transcript_rewritten_in_place_is_read_again() {
        let user = agy_step(
            0,
            "USER_INPUT",
            "DONE",
            serde_json::json!({"content": "<USER_REQUEST>\nbuild\n</USER_REQUEST>"}),
        );
        let reply = |status: &str, text: &str| {
            agy_step(
                1,
                "PLANNER_RESPONSE",
                status,
                serde_json::json!({"content": text}),
            )
        };
        let mut page = AgyPage::open(&[user.clone(), reply("RUNNING", "Bui")]);
        assert_eq!(
            page.shown(),
            shows(&[("agy:0:user", "build"), ("agy:1:text", "Bui")])
        );
        let longer = [user.clone(), reply("DONE", "Built everything.")].concat();
        assert!(longer.len() > std::fs::metadata(page.path()).unwrap().len() as usize);
        std::fs::write(page.path(), &longer).unwrap();
        page.follow();
        assert_eq!(
            page.shown(),
            shows(&[("agy:0:user", "build"), ("agy:1:text", "Built everything.")]),
            "rewritten longer"
        );
        let same = [user.clone(), reply("DONE", "Built EVERYTHING.")].concat();
        assert_eq!(same.len(), longer.len());
        std::fs::write(page.path(), &same).unwrap();
        page.follow();
        assert_eq!(
            page.shown(),
            shows(&[("agy:0:user", "build"), ("agy:1:text", "Built EVERYTHING.")]),
            "rewritten to the same length"
        );
        page.append(&agy_step(
            2,
            "USER_INPUT",
            "DONE",
            serde_json::json!({"content": "<USER_REQUEST>\nthanks\n</USER_REQUEST>"}),
        ));
        assert_eq!(
            page.shown(),
            shows(&[
                ("agy:0:user", "build"),
                ("agy:1:text", "Built EVERYTHING."),
                ("agy:2:user", "thanks"),
            ]),
            "and an append after it is an append"
        );
        assert_eq!(
            page.follow(),
            0,
            "a change that changes nothing sends nothing"
        );
    }

    /// Synthetic, codex's case on 5597528: one step whose 70 KiB of
    /// thinking outlasts any check of the file's end, its reply rewritten
    /// in place at the same length. The page shows what the file says,
    /// live and on a fresh connection.
    #[test]
    fn a_large_agy_step_rewritten_at_its_own_length_shows_its_new_reply() {
        let step = |content: &str| {
            agy_step(
                0,
                "PLANNER_RESPONSE",
                "DONE",
                serde_json::json!({"content": content, "thinking": "t".repeat(70 * 1024)}),
            )
        };
        let mut page = AgyPage::open(&[step("Draft")]);
        let text = |page: &AgyPage| page.shown()[1].clone();
        assert_eq!(text(&page), ("agy:0:text".to_string(), "Draft".to_string()));
        std::fs::write(page.path(), step("Final")).unwrap();
        assert_eq!(page.follow(), 1, "the one turn that changed");
        assert_eq!(text(&page), ("agy:0:text".to_string(), "Final".to_string()));
    }

    #[test]
    fn recorded_questions_keep_content_and_identity_when_a_result_arrives() {
        use super::super::transcript::{Parsed, parse};
        use clank_core::vocab::Tool;

        let input = serde_json::json!({"questions":[{"id":"choice", "header":"Choice",
            "question":"Choose a path?", "options":[{"label":"A","description":"First"}]}]});
        let line = serde_json::json!({"type":"response_item","ordinal":3,"payload":{
            "type":"function_call", "call_id":"question-call", "name":"request_user_input",
            "arguments": input.to_string()}})
        .to_string();
        let Parsed::Turn(question) = parse(Tool::Codex, &line).remove(0) else {
            panic!("question turn")
        };
        let feed = Feed::new();
        feed.claim_turns("codex", 1, Some("session"));
        feed.turns_reset("codex", 1, "session", 1, vec![question.clone()]);
        let (frames, mut rx) = test_connect(&feed);
        let mut page = PageModel::default();
        for f in frames {
            page.apply(&f);
        }
        // A result from an obsolete transcript owner cannot resolve this card.
        feed.tool_output(
            "codex",
            2,
            "session",
            1,
            "question-call",
            "stale".into(),
            vec![],
        );
        assert!(rx.try_recv().is_err());
        feed.tool_output(
            "codex",
            1,
            "session",
            1,
            "question-call",
            "cancelled".into(),
            vec![],
        );
        page.apply(&rx.try_recv().unwrap());
        let window = &page.agents["codex"];
        assert_eq!(window.turns.len(), 1);
        assert_eq!(window.turns[0].id, "question-call");
        let Body::Tool {
            question: Some(content),
            output: Some(output),
            input: raw,
            ..
        } = &window.turns[0].body
        else {
            panic!("question and result retained")
        };
        assert_eq!(content.fields[0].id.as_deref(), Some("choice"));
        assert_eq!(content.fields[0].question, "Choose a path?");
        assert_eq!(raw, &input.to_string());
        assert_eq!(output, "cancelled");
    }

    /// A turn for a stale session or generation is dropped — by the
    /// feed and by the page — and a `turns` frame with a new
    /// generation clears what was there.
    #[test]
    fn stale_turns_are_dropped_and_a_new_generation_clears() {
        let feed = Feed::new();
        feed.claim_turns("claude", 1, Some("s1"));
        feed.turns_reset("claude", 1, "s1", 1, vec![say("a", "one")]);
        let (frames, mut rx) = test_connect(&feed);
        feed.turn("claude", 1, "s1", 0, say("old-gen", "x"));
        feed.turn("claude", 1, "s0", 1, say("old-session", "x"));
        assert!(rx.try_recv().is_err(), "the feed forwards neither");
        let mut page = PageModel::default();
        for f in frames {
            page.apply(&f);
        }
        // The page enforces the same scope on its own.
        page.apply(&turn_frame("claude", "s1", 0, &say("old-gen", "x")).to_sse());
        page.apply(&turn_frame("claude", "s0", 1, &say("old-session", "x")).to_sse());
        assert_eq!(page.agents["claude"].turns.len(), 1);
        // The file was re-read: generation 2 replaces the window.
        feed.turns_reset("claude", 1, "s1", 2, vec![say("z", "fresh")]);
        page.apply(&rx.try_recv().unwrap());
        let w = &page.agents["claude"];
        assert_eq!(
            (w.generation, w.turns[0].id.as_str(), w.turns.len()),
            (2, "z", 1)
        );
        // A rebind to another session is a new window too.
        feed.turns_reset("claude", 1, "s2", 1, vec![]);
        page.apply(&rx.try_recv().unwrap());
        assert_eq!(
            (
                page.agents["claude"].session.as_str(),
                page.agents["claude"].turns.len()
            ),
            ("s2", 0)
        );
    }

    /// The window is bounded from the front, on the feed and on the
    /// page alike.
    #[test]
    fn the_window_keeps_the_last_turns_only() {
        let feed = Feed::new();
        let many: Vec<Turn> = (0..TURNS_KEPT + 5)
            .map(|i| say(&format!("t{i}"), "x"))
            .collect();
        feed.claim_turns("claude", 1, Some("s1"));
        feed.turns_reset("claude", 1, "s1", 1, many);
        let w = &feed.snapshot().turns["claude"];
        assert_eq!(w.turns.len(), TURNS_KEPT);
        assert_eq!(w.turns[0].id, "t5");
    }

    /// A listing that drops a pane drops what was retained for it:
    /// a closed pane's stale viewport must not be replayed to the
    /// next browser as if it were live.
    #[test]
    fn a_dropped_pane_takes_its_viewport_with_it() {
        let feed = Feed::new();
        feed.panes(vec![
            meta("terminal_5", "claude", 120),
            meta("terminal_9", "codex", 60),
        ]);
        feed.event(fixture_events().remove(0));
        feed.panes(vec![meta("terminal_9", "codex", 60)]);
        let s = feed.snapshot();
        assert!(s.viewports.is_empty() && s.panes.len() == 1);
    }
}
