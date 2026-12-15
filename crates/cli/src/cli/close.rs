//! `clank close` — stop what clank runs for a repo, and with `--rm`
//! delete the repo once none of it is left.
//!
//! Only what clank can prove is the repo's is touched, never anything
//! found by matching process text. A process is signalled only at a pid
//! whose recorded birth it still has and whose command line is the clank
//! process meant; a pane is closed only when zellij reports clank launched
//! it for this repo, or it is an agent pane in the repo's tab that clank
//! recorded owning. A zellij session can hold unrelated tabs and panes,
//! and they are left alone. Whatever clank cannot prove gone is reported,
//! and that refuses `--rm`.
//!
//! The order is forced. The TUI reconciles the roster into panes and would
//! reopen an agent's closed pane, so it goes first; an agent's waits start
//! the monitor again, so the monitor goes last, and only once no agent is
//! left.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::cli::monitor::upgrade::{self, Retirement};
use crate::cli::open_zellij::{self, CallerIdentity, PaneIdentity, SessionScan, Unresolved};
use crate::cli::session_holder::{ClaudeQuery, ClaudeSession};
use crate::cli::zellij_endpoint::Session;
use crate::proc_identity::ProcToken;
use clank_core::agent_config::LaunchConfig;

use super::{CloseArgs, resolve_repo};

/// How often, and how far apart, a closed pane still listed is looked at
/// again before it counts as open.
const PANE_LOOKS: u32 = 20;
const PANE_PAUSE: Duration = Duration::from_millis(250);
/// How long one zellij scan may wait on a session.
const SCAN_DEADLINE: Duration = Duration::from_secs(2);

pub async fn run(args: CloseArgs) -> anyhow::Result<()> {
    let repo = resolve_repo(args.repo.as_deref())?;
    let removal = match args.rm {
        true => {
            let given = args.repo.clone().unwrap_or_else(|| repo.clone());
            Some(removal_target(&given, &Here::process()?, args.yes)?)
        }
        false => None,
    };
    let report = close(
        &repo,
        removal.as_ref(),
        &mut Live {
            looks_left: PANE_LOOKS,
        },
    );
    println!("closing {}", repo.display());
    for line in &report.lines {
        println!("  {line}");
    }
    for line in &report.removed {
        println!("{line}");
    }
    let remaining = report.remaining();
    if remaining > 0 {
        let removal = match (&removal, &report.not_removed) {
            (Some(_), Some(why)) => format!(" Nothing was removed: {why}."),
            _ => String::new(),
        };
        anyhow::bail!(
            "{remaining} thing(s) of {} may still be running.{removal} Its sessions are \
             still bound, so `clank open` resumes the team.",
            repo.display()
        );
    }
    if let Some(why) = &report.not_removed {
        anyhow::bail!(
            "everything is stopped, but {} was not removed: {why}",
            repo.display()
        );
    }
    if report.lines.iter().all(|l| l.fate == Fate::Absent) {
        println!("nothing of {} was running", repo.display());
    }
    Ok(())
}

/// A process this command proved is the one it means to stop: a pid
/// that names one process and not this one, whose birth was recorded and
/// is still the birth at that pid. The only thing [`CloseIo::stop`]
/// accepts, so nothing reaches a signal on a bare number.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Proven {
    pid: crate::signal::Pid,
    birth: ProcToken,
}

impl Proven {
    /// `recorded` is the birth written beside the pid; `now` is the birth
    /// at the pid as read just before.
    fn new(pid: i32, recorded: Option<ProcToken>, now: Option<ProcToken>) -> Result<Self, String> {
        let target =
            crate::signal::Pid::new(pid).ok_or(format!("pid {pid} names no single process"))?;
        if pid == std::process::id() as i32 {
            return Err(format!("pid {pid} is this command"));
        }
        let birth = recorded
            .filter(|b| !matches!(b, ProcToken::Unrecognised))
            .ok_or(format!(
                "no birth this build can check was recorded for pid {pid}"
            ))?;
        if now.as_ref() != Some(&birth) {
            return Err(format!(
                "pid {pid} is no longer the process recorded: it ended, or its number was reused"
            ));
        }
        Ok(Self { pid: target, birth })
    }
}

/// Who holds one of the repo's leases.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Holding {
    Free,
    Held(Proven),
    /// Held, by a process clank cannot prove is the one meant.
    Unproven(String),
}

/// What became of one thing the repo runs. Only positive evidence is
/// anything but [`Fate::Remains`]: a free lease, or a complete listing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fate {
    /// Its lease was free: it was not running.
    Absent,
    /// It was stopped, and its lease is free.
    Stopped,
    /// A pane closed, and a complete listing no longer has it live.
    Closed(seen::Unlisted),
    /// Still running, or not known to be gone, for this reason.
    Remains(String),
}

/// What one look at every zellij session established. An absence is
/// evidence only from a look that saw every session, so only [`Complete`]
/// can say a pane is gone.
mod seen {
    use crate::cli::open_zellij::{SessionPane, SessionScan};
    use crate::cli::zellij_endpoint::Session;

    pub(super) enum Seen {
        Complete(Complete),
        /// Some sessions, or all of them, went unseen.
        Uncertain {
            panes: Vec<SessionPane>,
            why: Vec<String>,
        },
    }

    /// A listing every session answered.
    pub(super) struct Complete(SessionScan);

    /// That a complete listing has a pane nowhere live. Only
    /// [`Complete::lacks`] makes one.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct Unlisted(());

    impl Seen {
        pub(super) fn of(scan: SessionScan) -> Self {
            let mut why = Vec::new();
            if scan.listing_failed {
                why.push("zellij's sessions could not be listed".to_string());
            }
            why.extend(
                scan.unanswered
                    .iter()
                    .map(|s| format!("zellij session {s} did not answer")),
            );
            match why.is_empty() {
                true => Seen::Complete(Complete(scan)),
                false => Seen::Uncertain {
                    panes: scan.panes,
                    why,
                },
            }
        }

        pub(super) fn panes(&self) -> &[SessionPane] {
            match self {
                Seen::Complete(c) => &c.0.panes,
                Seen::Uncertain { panes, .. } => panes,
            }
        }
    }

    impl Complete {
        pub(super) fn scan(&self) -> &SessionScan {
            &self.0
        }

        pub(super) fn lacks(&self, session: &Session, pane: &str) -> Option<Unlisted> {
            let live = self.0.panes.iter().any(|sp| {
                sp.session == *session && sp.pane.pane_id() == pane && !sp.pane.has_exited()
            });
            (!live).then_some(Unlisted(()))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    what: String,
    fate: Fate,
}

impl std::fmt::Display for Line {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.fate {
            Fate::Absent => write!(f, "{}: not running", self.what),
            Fate::Stopped => write!(f, "{}: stopped", self.what),
            Fate::Closed(_) => write!(f, "{}: closed", self.what),
            Fate::Remains(why) => write!(f, "{}: STILL RUNNING — {why}", self.what),
        }
    }
}

#[derive(Debug, Default)]
struct Report {
    lines: Vec<Line>,
    removed: Vec<String>,
    /// Why `--rm` removed nothing, when it was asked and did not.
    not_removed: Option<String>,
}

impl Report {
    fn push(&mut self, what: impl Into<String>, fate: Fate) {
        self.lines.push(Line {
            what: what.into(),
            fate,
        });
    }

    fn remaining(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| matches!(l.fate, Fate::Remains(_)))
            .count()
    }

    /// Proof that nothing the report covers is left, which removal needs.
    fn all_gone(&self) -> Option<AllGone> {
        (self.remaining() == 0).then_some(AllGone(()))
    }
}

/// That every line of a report is positive evidence of absence.
struct AllGone(());

/// That the repo's TUI is not running, so nothing will reopen a pane
/// closed after this was taken.
struct ReconcilerGone(());

/// The world `close` acts on.
trait CloseIo {
    fn scan(&mut self) -> SessionScan;
    fn caller(&mut self) -> CallerIdentity;
    /// The roster's labels, or why it could not be read.
    fn roster(&mut self, repo: &Path) -> Result<BTreeSet<String>, String>;
    /// The labels whose panes clank recorded owning in `repo`.
    fn owned(&mut self, repo: &Path) -> Result<BTreeSet<String>, String>;
    fn tui(&mut self, repo: &Path) -> Holding;
    fn monitor(&mut self, repo: &Path) -> Holding;
    /// TERM, then KILL, each sent only while the pid still has its birth.
    fn stop(&mut self, process: &Proven) -> Retirement;
    fn close_pane(
        &mut self,
        session: &Session,
        pane: &str,
        _: &ReconcilerGone,
    ) -> Result<(), String>;
    fn background(&mut self, repo: &Path) -> Background;
    /// Pause before looking at the panes again; `false` once out of looks.
    fn settle(&mut self) -> bool;
    fn remove(&mut self, removal: &Removal, _: &AllGone) -> anyhow::Result<Vec<String>>;
}

/// The panes of `repo` one scan found to close, and what it could not
/// settle.
#[derive(Debug, Default)]
struct PanePlan {
    close: Vec<(Session, String, String)>,
    doubts: Vec<(String, String)>,
    /// Panes of the repo deliberately left open.
    kept: Vec<(Session, String)>,
}

fn describe_pane(session: &Session, pane: &str) -> String {
    format!("pane {pane} in zellij session `{session}`")
}

/// Which of `scan`'s panes are `repo`'s to close. A pane clank launched
/// for the repo is, wherever it is. In the repo's tab, so is an agent pane
/// whose label clank recorded owning; a pane there that reads as a label
/// clank never owned, or as more than one, is a doubt.
fn plan_panes(
    seen: &seen::Seen,
    repo: &Path,
    labels: Result<(BTreeSet<String>, BTreeSet<String>), String>,
    caller: &CallerIdentity,
) -> PanePlan {
    let mut plan = PanePlan::default();
    if let seen::Seen::Uncertain { why, .. } = seen {
        plan.doubts.extend(why.iter().map(|why| {
            (
                "zellij".to_string(),
                format!("{why}, so this repo's panes there were not seen"),
            )
        }));
    }
    let is_caller = |session: &Session, pane: &str| match caller {
        CallerIdentity::Pane {
            session: ep,
            pane_id,
        } => session.endpoint() == ep && pane == pane_id,
        _ => false,
    };
    let take = |plan: &mut PanePlan, session: &Session, pane: String, what: String| {
        let at = describe_pane(session, &pane);
        if is_caller(session, &pane) {
            plan.doubts.push((
                format!("{what}, {at}"),
                "it runs this command, which does not close its own pane".into(),
            ));
            plan.kept.push((session.clone(), pane));
        } else {
            plan.close.push((session.clone(), pane, what));
        }
    };
    for sp in seen.panes() {
        if open_zellij::launched_for(&sp.pane, repo) {
            take(
                &mut plan,
                &sp.session,
                sp.pane.pane_id(),
                "clank pane".into(),
            );
        }
    }
    let seen::Seen::Complete(complete) = seen else {
        return plan;
    };
    let (roster, owned) = match labels {
        Ok(labels) => labels,
        Err(why) => {
            plan.doubts.push((
                "this repo's agent panes".into(),
                format!("{why}, so which panes in its tab are its agents' cannot be told"),
            ));
            return plan;
        }
    };
    let mut candidates = roster;
    candidates.extend(owned.iter().cloned());
    let (session, ws) = match open_zellij::scan_workspace(complete.scan(), repo, candidates) {
        Ok(found) => found,
        Err(Unresolved::NoAnchor) => return plan,
        Err(why) => {
            plan.doubts.push((
                "this repo's tab".into(),
                format!("{why}, so the agent panes clank adopted there cannot be found"),
            ));
            return plan;
        }
    };
    for sp in complete
        .scan()
        .panes
        .iter()
        .filter(|sp| sp.session == session)
    {
        if open_zellij::launched_for(&sp.pane, repo) {
            continue;
        }
        let pane = sp.pane.pane_id();
        match ws.identify(&sp.pane) {
            PaneIdentity::Agent(label) if owned.contains(&label) => {
                take(&mut plan, &session, pane, format!("agent `{label}`'s pane"));
            }
            PaneIdentity::Agent(label) => plan.doubts.push((
                describe_pane(&session, &pane),
                format!(
                    "it is titled as agent `{label}` in this repo's tab, but clank never \
                     recorded opening it, so it was left open"
                ),
            )),
            PaneIdentity::Ambiguous(labels) => plan.doubts.push((
                describe_pane(&session, &pane),
                format!(
                    "its title reads as {} in this repo's tab, so whose it is cannot be \
                     told; it was left open",
                    labels
                        .iter()
                        .map(|l| format!("`{l}`"))
                        .collect::<Vec<_>>()
                        .join(" or ")
                ),
            )),
            PaneIdentity::Unknown => {}
        }
    }
    plan
}

/// Stop what `held` names, then look again with `look`: gone only once
/// the lease is free.
fn stopped<I: CloseIo>(io: &mut I, held: Holding, look: impl FnOnce(&mut I) -> Holding) -> Fate {
    let process = match held {
        Holding::Free => return Fate::Absent,
        Holding::Unproven(why) => return Fate::Remains(why),
        Holding::Held(process) => process,
    };
    let pid = process.pid;
    match io.stop(&process) {
        Retirement::Exited | Retirement::Killed | Retirement::Gone => {}
        Retirement::StillRunning => {
            return Fate::Remains(format!("pid {pid} did not exit after TERM and KILL"));
        }
        Retirement::Unverified => {
            return Fate::Remains(format!(
                "pid {pid} could not be looked at, so nothing was sent"
            ));
        }
    }
    match look(io) {
        Holding::Free => Fate::Stopped,
        _ => Fate::Remains(format!(
            "pid {pid} ended, but the lease is held again: something started another"
        )),
    }
}

/// Stop everything of `repo`'s that clank can prove, in the order that
/// keeps it stopped, then delete it as `removal` says if nothing is left.
fn close(repo: &Path, removal: Option<&Removal>, io: &mut impl CloseIo) -> Report {
    let mut report = Report::default();
    let labels = io
        .roster(repo)
        .map_err(|why| format!("its roster could not be read ({why})"))
        .and_then(|roster| {
            let owned = io.owned(repo).map_err(|why| {
                format!("clank's record of the panes it owns could not be read ({why})")
            })?;
            Ok((roster, owned))
        });
    let caller = io.caller();
    let seen = seen::Seen::of(io.scan());
    let plan = plan_panes(&seen, repo, labels, &caller);

    let held = io.tui(repo);
    let tui = stopped(io, held, |io| io.tui(repo));
    let reconciler = matches!(tui, Fate::Absent | Fate::Stopped).then_some(ReconcilerGone(()));
    report.push("TUI", tui);

    let mut agents_left = !plan.doubts.is_empty();
    for (what, why) in plan.doubts {
        report.push(what, Fate::Remains(why));
    }
    let Some(reconciler) = reconciler else {
        for (session, pane, what) in plan.close {
            report.push(
                format!("{what}, {}", describe_pane(&session, &pane)),
                Fate::Remains("left open: the TUI, which would reopen it, is still running".into()),
            );
        }
        report.push(
            "monitor",
            Fate::Remains("left running: the TUI is still running".into()),
        );
        return refuse_removal(report, removal);
    };
    let mut closing = Vec::new();
    for (session, pane, what) in plan.close {
        // A refusal is judged by the listing, not taken as failure: the
        // TUI's own pane can close itself as the TUI exits.
        let refused = io.close_pane(&session, &pane, &reconciler).err();
        let at = format!("{what}, {}", describe_pane(&session, &pane));
        closing.push(Closing {
            session,
            pane,
            at,
            refused,
        });
    }
    for (what, fate) in panes_gone(repo, closing, &plan.kept, io) {
        agents_left |= matches!(fate, Fate::Remains(_));
        report.push(what, fate);
    }
    let background = io.background(repo);
    for (what, why) in background.running {
        agents_left = true;
        report.push(what, Fate::Remains(why));
    }
    for (what, why) in background.unknown {
        agents_left = true;
        report.push(what, Fate::Remains(format!("not known gone: {why}")));
    }

    let monitor = if agents_left {
        Fate::Remains(
            "left running: this repo's agents are not all known to be gone, and their waits \
             would start it again"
                .into(),
        )
    } else {
        let held = io.monitor(repo);
        stopped(io, held, |io| io.monitor(repo))
    };
    report.push("monitor", monitor);
    if io.tui(repo) != Holding::Free {
        report.push(
            "TUI",
            Fate::Remains("a TUI took the repo's lease again while it closed".into()),
        );
    }

    let Some(all_gone) = report.all_gone() else {
        return refuse_removal(report, removal);
    };
    if let Some(removal) = removal {
        match io.remove(removal, &all_gone) {
            Ok(said) => report.removed = said,
            Err(e) => report.not_removed = Some(format!("{e:#}")),
        }
    }
    report
}

fn refuse_removal(mut report: Report, removal: Option<&Removal>) -> Report {
    if removal.is_some() {
        report.not_removed = Some("not everything it runs is known to be gone".into());
    }
    report
}

/// A pane zellij was told to close, and what it answered.
struct Closing {
    session: Session,
    pane: String,
    at: String,
    refused: Option<String>,
}

/// Look again until a complete listing has every pane in `closing` gone
/// or exited, while [`CloseIo::settle`] allows. A pane clank launched for
/// `repo` that is in neither `closing` nor `kept` was opened since the
/// plan, and is still running. A final listing that missed a session
/// proves nothing gone, whether or not anything was closed.
fn panes_gone(
    repo: &Path,
    closing: Vec<Closing>,
    kept: &[(Session, String)],
    io: &mut impl CloseIo,
) -> Vec<(String, Fate)> {
    loop {
        let seen = seen::Seen::of(io.scan());
        let settled = match &seen {
            seen::Seen::Complete(c) => closing
                .iter()
                .all(|p| c.lacks(&p.session, &p.pane).is_some()),
            seen::Seen::Uncertain { .. } => false,
        };
        if !settled && io.settle() {
            continue;
        }
        let complete = match seen {
            seen::Seen::Complete(complete) => complete,
            seen::Seen::Uncertain { why, .. } => {
                let why = why.join("; ");
                let mut out: Vec<(String, Fate)> = closing
                    .into_iter()
                    .map(|p| {
                        (
                            p.at,
                            Fate::Remains(format!("after closing, {why}: it is not known gone")),
                        )
                    })
                    .collect();
                out.push((
                    "zellij".into(),
                    Fate::Remains(format!(
                        "after closing, {why}: no pane of this repo is known gone there"
                    )),
                ));
                return out;
            }
        };
        let mut out: Vec<(String, Fate)> = Vec::new();
        for p in closing.iter() {
            let fate = match (complete.lacks(&p.session, &p.pane), &p.refused) {
                (Some(gone), _) => Fate::Closed(gone),
                (None, Some(why)) => Fate::Remains(format!("zellij did not close it: {why}")),
                (None, None) => {
                    Fate::Remains("still open after zellij was told to close it".into())
                }
            };
            out.push((p.at.clone(), fate));
        }
        for sp in &complete.scan().panes {
            let pane = sp.pane.pane_id();
            let known = |(s, p): (&Session, &String)| *s == sp.session && *p == pane;
            if sp.pane.has_exited()
                || !open_zellij::launched_for(&sp.pane, repo)
                || closing.iter().any(|c| known((&c.session, &c.pane)))
                || kept.iter().any(|(s, p)| known((s, p)))
            {
                continue;
            }
            out.push((
                format!("clank pane, {}", describe_pane(&sp.session, &pane)),
                Fate::Remains("it was opened while the team closed".into()),
            ));
        }
        return out;
    }
}

/// What `--rm` deletes, validated before anything is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Removal {
    path: PathBuf,
    target: Target,
    warrant: Warrant,
}

/// What the directory to delete is, which decides how it is deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// Where [`super::fork::resolve_fork`] finds the fork `name` of
    /// `main`. Being found there is not evidence clank made it.
    Fork(Discovered),
    /// A linked worktree of `main` that is no fork of it.
    Worktree { main: PathBuf },
    /// A repository of its own.
    Plain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Discovered {
    main: PathBuf,
    kind: super::fork::ForkKind,
    name: String,
}

/// Why the directory may be deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Warrant {
    /// `clank fork create` recorded making it, and deletion still refuses
    /// uncommitted work and a clone's unpushed commits; or `clank spawn`
    /// did, and its team has added nothing since.
    Created(provenance::Created),
    /// The person confirmed deleting it and whatever it holds.
    Confirmed,
}

mod provenance {
    use super::Discovered;
    use crate::cli::fork::{ForkKind, WORKTREE_KIND, load_fork_descriptor};
    use std::path::Path;

    /// That clank made what is at a path: [`created`] found the fork its
    /// descriptor names, or [`spawned`] a spawned team holding only what
    /// `clank spawn` gave it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct Created(());

    /// That `clank spawn` made the repository at `at` and its team has
    /// added nothing since: its refs are exactly HEAD and the branch spawn
    /// committed on, both at the seed commit it recorded, every reflog entry
    /// names only that commit, and the work tree is clean. Work kept on
    /// another branch, a tag, a stash, or left in a reflog by a reset would
    /// exist nowhere else, so any of it withholds the proof.
    pub(super) fn spawned(at: &Path) -> anyhow::Result<Option<Created>> {
        let Some(record) = crate::cli::spawn::load_record(at)? else {
            return Ok(None);
        };
        let (Some(base), Some(branch)) = (record.base, record.branch) else {
            return Ok(None);
        };
        let named = crate::git_io::named_objects(at)?;
        let ours = |name: &str| {
            name == "HEAD"
                || name == branch
                || name == "HEAD@{log}"
                || name.strip_suffix("@{log}") == Some(branch.as_str())
        };
        let only_the_seed = named.iter().all(|(name, id)| *id == base && ours(name))
            && named.iter().any(|(name, _)| *name == branch);
        Ok((only_the_seed && crate::git_io::working_tree_clean(at)?).then_some(Created(())))
    }

    pub(super) fn created(at: &Path, fork: &Discovered) -> anyhow::Result<Option<Created>> {
        let canonical = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let kind = match fork.kind {
            ForkKind::Worktree => WORKTREE_KIND,
            ForkKind::Clone => "clone",
        };
        Ok(match load_fork_descriptor(at)? {
            Some(d)
                if d.kind == kind
                    && d.branch == fork.name
                    && canonical(&d.source) == canonical(&fork.main) =>
            {
                Some(Created(()))
            }
            _ => None,
        })
    }
}

/// Where this command runs from, for the targets `--rm` must refuse.
struct Here {
    home: Option<PathBuf>,
    cwd: PathBuf,
}

impl Here {
    fn process() -> anyhow::Result<Self> {
        // A HOME that does not exist cannot be inside the target, so its
        // spelling is enough; the cwd exists, and must be compared resolved.
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|p| dunce::canonicalize(&p).unwrap_or(p));
        Ok(Self {
            home,
            cwd: dunce::canonicalize(std::env::current_dir()?)?,
        })
    }
}

/// What `--rm` would delete for the path `given`, or why it must not.
/// Refused: a symlink, `/`, the home directory or one holding it, a
/// directory this command runs inside, anything that is not the root of a
/// clank repo, and a repo with linked worktrees. Without `confirmed`, only
/// a fork `clank fork create` recorded making is deleted.
fn removal_target(given: &Path, here: &Here, confirmed: bool) -> anyhow::Result<Removal> {
    let refuse = |why: String| anyhow::anyhow!("--rm refused: {why}. Nothing was closed.");
    let meta = std::fs::symlink_metadata(given)
        .map_err(|e| refuse(format!("{} cannot be read: {e}", given.display())))?;
    if meta.file_type().is_symlink() {
        return Err(refuse(format!(
            "{} is a symlink; name the directory itself",
            given.display()
        )));
    }
    let path = dunce::canonicalize(given)?;
    let shown = path.display();
    if path.parent().is_none() {
        return Err(refuse(format!("{shown} is the filesystem root")));
    }
    let Some(home) = &here.home else {
        return Err(refuse(format!(
            "HOME is unset, so whether {shown} holds your home directory cannot be told"
        )));
    };
    if home.starts_with(&path) {
        return Err(refuse(format!("{shown} is or holds your home directory")));
    }
    if here.cwd.starts_with(&path) {
        return Err(refuse(format!(
            "this command runs inside {shown}; run it from elsewhere"
        )));
    }
    let root =
        crate::git_io::discover_work_dir(&path)?.map(|r| dunce::canonicalize(&r).unwrap_or(r));
    if root.as_deref() != Some(path.as_path()) {
        return Err(refuse(format!(
            "{shown} is not the root of a git work tree"
        )));
    }
    if crate::agent_store::repo_config::read(&path)?.is_none() {
        return Err(refuse(format!(
            "{shown} is not a clank repo (it has no .clank/config.json)"
        )));
    }
    let canonical = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let main = canonical(&super::fork::main_repo_root(&path)?);
    let fork_of = |main: &Path, name: &str| -> anyhow::Result<Option<Discovered>> {
        Ok(match super::fork::resolve_fork(main, name)? {
            Some((kind, at)) if canonical(&at) == path => Some(Discovered {
                main: main.to_path_buf(),
                kind,
                name: name.to_string(),
            }),
            _ => None,
        })
    };
    let target = if main != path {
        let fork = match crate::git_io::current_branch_at(&path)? {
            Some(branch) => fork_of(&main, &branch)?,
            None => None,
        };
        fork.map_or(Target::Worktree { main }, Target::Fork)
    } else {
        let worktrees = crate::git_plumbing::worktree_list_porcelain(&path)?
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count();
        if worktrees > 1 {
            return Err(refuse(format!(
                "{shown} has linked worktrees; close and remove them first"
            )));
        }
        let clone = match super::fork::load_fork_descriptor(&path)? {
            Some(d) if d.kind == "clone" => fork_of(&canonical(&d.source), &d.branch)?,
            _ => None,
        };
        clone.map_or(Target::Plain, Target::Fork)
    };
    let created = match &target {
        Target::Fork(fork) => provenance::created(&path, fork)?,
        Target::Plain => provenance::spawned(&path)?,
        Target::Worktree { .. } => None,
    };
    let warrant = match (created, confirmed) {
        (_, true) => Warrant::Confirmed,
        (Some(created), false) => Warrant::Created(created),
        (None, false)
            if matches!(target, Target::Plain)
                && crate::cli::spawn::load_record(&path)?.is_some() =>
        {
            return Err(refuse(format!(
                "{shown}'s team has added work since `clank spawn` made it; pass --yes to \
                 delete it anyway"
            )));
        }
        (None, false) => {
            return Err(refuse(format!(
                "clank has no record of creating {shown}; pass --yes to delete it anyway"
            )));
        }
    };
    Ok(Removal {
        path,
        target,
        warrant,
    })
}

/// Delete what `removal` names, once `all_gone` shows nothing of it runs:
/// a fork as `clank fork remove` does, a linked worktree through git, which
/// keeps its branch, anything else from the disk.
fn remove(removal: &Removal, _: &AllGone) -> anyhow::Result<Vec<String>> {
    let path = &removal.path;
    let confirmed = removal.warrant == Warrant::Confirmed;
    match &removal.target {
        Target::Fork(fork) => {
            super::fork::remove_fork(&fork.main, fork.kind, &fork.name, path, confirmed, "--yes")
        }
        Target::Worktree { main } => {
            crate::git_plumbing::worktree_remove(main, path, confirmed)?;
            Ok(vec![format!(
                "removed linked worktree {} (its branch is kept)",
                path.display()
            )])
        }
        Target::Plain => {
            if !confirmed && provenance::spawned(path)?.is_none() {
                anyhow::bail!(
                    "{}'s team added work after `clank spawn` made it; pass --yes to delete it anyway",
                    path.display()
                );
            }
            std::fs::remove_dir_all(path)?;
            Ok(vec![format!("removed {}", path.display())])
        }
    }
}

struct Live {
    looks_left: u32,
}

impl CloseIo for Live {
    fn scan(&mut self) -> SessionScan {
        open_zellij::panes_in_all_sessions(SCAN_DEADLINE)
    }
    fn caller(&mut self) -> CallerIdentity {
        open_zellij::caller_identity()
    }
    fn roster(&mut self, repo: &Path) -> Result<BTreeSet<String>, String> {
        match crate::agent_store::try_resolve_via_team(repo) {
            Ok(None) => Ok(BTreeSet::new()),
            Ok(Some(set)) => Ok(super::agent::registered_labels(&set).into_iter().collect()),
            Err(e) => Err(format!("{e:#}")),
        }
    }
    fn owned(&mut self, repo: &Path) -> Result<BTreeSet<String>, String> {
        super::pane_owners::load(repo)
            .map(Option::unwrap_or_default)
            .map_err(|e| format!("{e:#}"))
    }
    fn tui(&mut self, repo: &Path) -> Holding {
        let (free, holder) = super::status_tui::lease::probe(repo);
        if free {
            return Holding::Free;
        }
        let Some(holder) = holder else {
            return Holding::Unproven(
                "a `clank tui` holds this repo's lease, but its holder record cannot be read"
                    .into(),
            );
        };
        match prove_tui(holder.pid, holder.birth) {
            Ok(process) => Holding::Held(process),
            Err(why) => Holding::Unproven(why),
        }
    }
    fn monitor(&mut self, repo: &Path) -> Holding {
        use crate::cli::monitor::{Published, published};
        match crate::cli::monitor::acquire_lease(repo) {
            // A lease file removed from under its holder is taken afresh,
            // so a free lease is checked against the monitor's own record.
            Ok(_) => {
                return match crate::cli::monitor::liveness(repo) {
                    crate::cli::monitor::Liveness::Running {
                        pid,
                        observed: Some(_),
                        ..
                    } => Holding::Unproven(format!(
                        "its lease is free, yet monitor pid {pid} still runs by the birth it \
                         recorded"
                    )),
                    _ => Holding::Free,
                };
            }
            Err(crate::cli::monitor::LeaseError::Busy(_)) => {}
            Err(e) => return Holding::Unproven(e.to_string()),
        }
        let pid = match published(repo) {
            Published::Ours(d) => d.pid,
            Published::Other { pid: Some(pid), .. } => pid,
            Published::Other { pid: None, .. } | Published::Nothing => {
                return Holding::Unproven(
                    "a monitor holds this repo's lease but names no pid".into(),
                );
            }
            Published::Untrusted(why) => return Holding::Unproven(why),
        };
        match prove_monitor(pid, repo) {
            Ok(process) => Holding::Held(process),
            Err(why) => Holding::Unproven(why),
        }
    }
    fn stop(&mut self, process: &Proven) -> Retirement {
        let pid = process.pid;
        upgrade::retire_with(
            || {
                upgrade::observe_with(
                    || crate::proc_identity::token_for(pid.get()),
                    || crate::signal::probe_process(pid.get()),
                    &process.birth,
                )
            },
            |sig| crate::signal::signal_process(pid, sig),
            upgrade::TERM_GRACE,
            Instant::now() + upgrade::TERM_GRACE + Duration::from_secs(3),
        )
    }
    fn close_pane(
        &mut self,
        session: &Session,
        pane: &str,
        _: &ReconcilerGone,
    ) -> Result<(), String> {
        open_zellij::close_pane_checked(session.endpoint(), pane)
    }
    fn background(&mut self, repo: &Path) -> Background {
        observe_background(
            crate::agent_store::identity::scan(repo).map_err(|e| format!("{e:#}")),
            crate::agent_store::try_resolve_via_team(repo).map_err(|e| format!("{e:#}")),
            |launch| ClaudeQuery::of_agent(repo, launch, &crate::agent_env::Process),
            super::session_holder::claude_agents_probe,
        )
    }
    fn settle(&mut self) -> bool {
        if self.looks_left == 0 {
            return false;
        }
        self.looks_left -= 1;
        std::thread::sleep(PANE_PAUSE);
        true
    }
    fn remove(&mut self, removal: &Removal, all_gone: &AllGone) -> anyhow::Result<Vec<String>> {
        remove(removal, all_gone)
    }
}

/// The process at `pid`, proven by its recorded birth to be the one that
/// took the lease, run by this user, and a `clank tui`.
fn prove_tui(pid: i32, recorded: Option<ProcToken>) -> Result<Proven, String> {
    use crate::proc_identity::inspect::{Inspection, inspect};
    let process = Proven::new(pid, recorded, crate::proc_identity::token_for(pid))?;
    let me = rustix::process::getuid().as_raw();
    match crate::proc_identity::uid_of(pid) {
        Some(uid) if uid == me => {}
        _ => return Err(format!("pid {pid} is not shown to run as this user")),
    }
    let Inspection::Verified(details) = inspect(pid, &process.birth) else {
        return Err(format!("pid {pid} could not be inspected"));
    };
    match details.argv {
        Ok(argv) if is_tui_argv(&argv) => Ok(process),
        _ => Err(format!("pid {pid} is not shown to be a `clank tui`")),
    }
}

/// `clank tui …`. A TUI from before the command's rename is not shown to
/// be one, so it is left as a doubt rather than stopped.
fn is_tui_argv(argv: &[std::ffi::OsString]) -> bool {
    let program = argv.first().map(Path::new).and_then(Path::file_name);
    program.is_some_and(|p| p == "clank") && argv.get(1).is_some_and(|sub| sub == "tui")
}

/// The monitor at `pid`, proven a `clank monitor start` of `repo` run by
/// this user, by a birth read on both sides of its command line.
fn prove_monitor(pid: i32, repo: &Path) -> Result<Proven, String> {
    let me = rustix::process::getuid().as_raw();
    let verified = upgrade::repo_of_monitor(pid, me)?;
    let canonical = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if canonical(&verified.repo) != canonical(repo) {
        return Err(format!(
            "pid {pid} is the monitor of {}, not of this repo",
            verified.repo.display()
        ));
    }
    Proven::new(
        pid,
        Some(verified.birth),
        crate::proc_identity::token_for(pid),
    )
}

/// What was seen of the repo's agents running outside any pane.
#[derive(Debug, Default, Clone)]
struct Background {
    /// Each still running, and how to reach it.
    running: Vec<(String, String)>,
    /// Each that could not be looked at, and why.
    unknown: Vec<(String, String)>,
}

/// The repo's Claude agents whose bound session runs in the background,
/// as Claude Code keeps one when its pane closes, from every binding
/// `scan` read. Each session is looked for in the store its agent's own
/// launch reads (`query_for`), asked once per distinct query by `probe`.
/// Claude names no pid for such a session, so it is reported, never
/// signalled. A binding, roster, query or listing that could not be
/// established is unknown, never an absence.
fn observe_background(
    scan: Result<crate::agent_store::identity::Scan, String>,
    roster: Result<Option<crate::cli::teams_config::RegisteredSet>, String>,
    query_for: impl Fn(Option<&LaunchConfig>) -> Result<ClaudeQuery, String>,
    mut probe: impl FnMut(&ClaudeQuery) -> Result<Vec<ClaudeSession>, String>,
) -> Background {
    use clank_core::vocab::Tool;
    let mut seen = Background::default();
    let scan = match scan {
        Ok(scan) => scan,
        Err(why) => {
            seen.unknown
                .push(("this repo's agent bindings".into(), why));
            return seen;
        }
    };
    if let Some(e) = scan.unreadable {
        seen.unknown
            .push(("an agent's session binding".into(), format!("{e:#}")));
    }
    let claude: Vec<_> = scan
        .bindings
        .into_iter()
        .filter(|(_, s)| s.tool == Tool::Claude)
        .collect();
    if claude.is_empty() {
        return seen;
    }
    let roster = match roster {
        Ok(roster) => roster,
        Err(why) => {
            seen.unknown.push((
                "this repo's Claude agents".into(),
                format!(
                    "its roster could not be read ({why}), so which program lists them is unknown"
                ),
            ));
            return seen;
        }
    };
    let mut listings = std::collections::BTreeMap::new();
    for (label, session) in claude {
        let what = format!("agent `{label}`'s Claude session {}", session.id.as_str());
        let Some(desc) = roster
            .as_ref()
            .and_then(|set| super::agent::find_in_set(set, &label))
        else {
            seen.unknown.push((
                what,
                "its agent is not on the roster, so the profile it ran under is unknown".into(),
            ));
            continue;
        };
        let query = match query_for(desc.launch.as_ref()) {
            Ok(query) => query,
            Err(why) => {
                seen.unknown.push((what, why));
                continue;
            }
        };
        let listing = match listings.entry(query) {
            std::collections::btree_map::Entry::Occupied(seen) => seen.into_mut(),
            std::collections::btree_map::Entry::Vacant(slot) => {
                let listing = probe(slot.key());
                slot.insert(listing)
            }
        };
        match listing {
            Err(why) => seen.unknown.push((what, why.clone())),
            Ok(listing) => {
                if let Some(entry) = listing
                    .iter()
                    .find(|c| c.kind == "background" && c.session_id == session.id.as_str())
                {
                    seen.running.push((
                        what,
                        format!(
                            "Claude Code keeps it in the background; `claude attach {}` and exit it",
                            entry.id.as_deref().unwrap_or("<id>")
                        ),
                    ));
                }
            }
        }
    }
    seen
}

#[cfg(test)]
#[path = "close_tests.rs"]
mod tests;
