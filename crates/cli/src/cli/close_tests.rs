use super::*;
use crate::cli::open_zellij::{SessionPane, ZellijPane};

fn token(n: u64) -> ProcToken {
    ProcToken::MacStart { sec: n, usec: 7 }
}

/// A process the fake world may "stop". Never signalled: only [`Fake`]
/// receives it.
fn proven(pid: i32) -> Proven {
    Proven::new(pid, Some(token(pid as u64)), Some(token(pid as u64))).unwrap()
}

/// One pane of the fake zellij world.
#[derive(Clone)]
struct Pane {
    session: &'static str,
    id: u32,
    tab: u32,
    title: String,
    command: String,
}

impl Pane {
    fn json(&self) -> String {
        serde_json::json!({
            "id": self.id,
            "title": self.title,
            "terminal_command": self.command,
            "tab_id": self.tab,
            "tab_name": format!("t{}", self.tab),
        })
        .to_string()
    }
}

/// A scripted world: zellij's panes, the two leases and their holders.
/// Stopping a holder frees its lease; closing a pane removes it. Every
/// stop, close and removal is recorded in order.
struct Fake {
    panes: Vec<Pane>,
    unanswered: Vec<String>,
    caller: CallerIdentity,
    roster: Result<BTreeSet<String>, String>,
    owned: Result<BTreeSet<String>, String>,
    tui: Holding,
    monitor: Holding,
    /// What a stop of the TUI's holder comes to.
    tui_stops: Retirement,
    /// Panes zellij refuses to close.
    stuck: Vec<String>,
    /// Panes gone before zellij is told to close them, so it refuses.
    vanished: Vec<String>,
    /// Panes zellij says it closed and keeps listing.
    lingering: Vec<String>,
    /// A pane that appears in the listing once the first pane is closed.
    late: Option<Pane>,
    /// How every listing after the first fails, if it does.
    later_scans: Option<Failure>,
    scans: usize,
    background: Background,
    effects: Vec<String>,
}

/// How a listing fails: zellij's session list, or one session's panes.
#[derive(Clone, Copy)]
enum Failure {
    Listing,
    Session,
}

const TUI_PID: i32 = 4242;
const MONITOR_PID: i32 = 4343;

impl Fake {
    /// `repo`'s TUI pane, two of its agent panes (one clank launched, one
    /// adopted), an unrelated pane in its tab, another repo's tab, a plain
    /// shell tab, and one of `repo`'s agents in another session.
    fn team(repo: &Path, other: &Path) -> Self {
        let base = repo.file_name().unwrap().to_string_lossy().to_string();
        let r = repo.display();
        let o = other.display();
        let pane = |session, id, tab, title: &str, command: String| Pane {
            session,
            id,
            tab,
            title: title.into(),
            command,
        };
        Self {
            panes: vec![
                pane("work", 1, 0, "", format!("clank tui --repo {r}")),
                pane(
                    "work",
                    2,
                    0,
                    &format!("🔨 boss · {base}"),
                    format!("clank agent start boss --repo {r}"),
                ),
                pane("work", 3, 0, &format!("codex · {base}"), "bash".into()),
                pane("work", 4, 0, "notes", "bash".into()),
                pane("work", 5, 1, "", format!("clank tui --repo {o}")),
                pane(
                    "work",
                    6,
                    1,
                    "boss",
                    format!("clank agent start boss --repo {o}"),
                ),
                pane("work", 7, 2, "shell", "bash".into()),
                pane(
                    "elsewhere",
                    1,
                    0,
                    "rev",
                    format!("clank agent start rev --repo {r}"),
                ),
            ],
            unanswered: Vec::new(),
            caller: CallerIdentity::NotInZellij,
            roster: Ok(["boss", "codex", "rev"].map(String::from).into()),
            owned: Ok(["boss", "codex"].map(String::from).into()),
            tui: Holding::Held(proven(TUI_PID)),
            monitor: Holding::Held(proven(MONITOR_PID)),
            tui_stops: Retirement::Exited,
            stuck: Vec::new(),
            lingering: Vec::new(),
            vanished: Vec::new(),
            late: None,
            later_scans: None,
            scans: 0,
            background: Background::default(),
            effects: Vec::new(),
        }
    }

    fn closed(&self) -> Vec<&str> {
        self.effects
            .iter()
            .filter_map(|e| e.strip_prefix("close "))
            .collect()
    }

    fn position(&self, effect: &str) -> Option<usize> {
        self.effects.iter().position(|e| e == effect)
    }
}

impl CloseIo for Fake {
    fn scan(&mut self) -> SessionScan {
        self.scans += 1;
        let failure = self.later_scans.filter(|_| self.scans > 1);
        let mut scan = SessionScan {
            panes: self
                .panes
                .iter()
                .map(|p| SessionPane {
                    session: p.session.into(),
                    pane: serde_json::from_str::<ZellijPane>(&p.json()).unwrap(),
                })
                .collect(),
            unanswered: self.unanswered.clone(),
            listing_failed: false,
        };
        match failure {
            None => {}
            Some(Failure::Listing) => {
                scan.panes.clear();
                scan.listing_failed = true;
            }
            Some(Failure::Session) => {
                scan.panes.retain(|sp| sp.session.name() != "work");
                scan.unanswered.push("`work`".into());
            }
        }
        scan
    }
    fn caller(&mut self) -> CallerIdentity {
        self.caller.clone()
    }
    fn roster(&mut self, _: &Path) -> Result<BTreeSet<String>, String> {
        self.roster.clone()
    }
    fn owned(&mut self, _: &Path) -> Result<BTreeSet<String>, String> {
        self.owned.clone()
    }
    fn tui(&mut self, _: &Path) -> Holding {
        self.tui.clone()
    }
    fn monitor(&mut self, _: &Path) -> Holding {
        self.monitor.clone()
    }
    fn stop(&mut self, process: &Proven) -> Retirement {
        if self.tui == Holding::Held(process.clone()) {
            self.effects.push("stop tui".into());
            if matches!(self.tui_stops, Retirement::Exited) {
                self.tui = Holding::Free;
            }
            return self.tui_stops;
        }
        if self.monitor == Holding::Held(process.clone()) {
            self.effects.push("stop monitor".into());
            self.monitor = Holding::Free;
            return Retirement::Exited;
        }
        panic!("stopped a process the world does not hold: {process:?}");
    }
    fn close_pane(
        &mut self,
        session: &Session,
        pane: &str,
        _: &ReconcilerGone,
    ) -> Result<(), String> {
        let name = format!("{}/{pane}", session.name());
        self.effects.push(format!("close {name}"));
        if self.stuck.contains(&name) {
            return Err("no such pane".into());
        }
        self.panes.extend(self.late.take());
        if self.vanished.contains(&name) {
            self.panes
                .retain(|p| !(p.session == session.name() && format!("terminal_{}", p.id) == pane));
            return Err("no such pane".into());
        }
        if self.lingering.contains(&name) {
            return Ok(());
        }
        self.panes
            .retain(|p| !(p.session == session.name() && format!("terminal_{}", p.id) == pane));
        Ok(())
    }
    fn background(&mut self, _: &Path) -> Background {
        self.background.clone()
    }
    fn settle(&mut self) -> bool {
        false
    }
    fn remove(&mut self, removal: &Removal, _: &AllGone) -> anyhow::Result<Vec<String>> {
        self.effects
            .push(format!("remove {}", removal.path.display()));
        Ok(vec!["removed".into()])
    }
}

struct Dirs {
    repo: tempfile::TempDir,
    other: tempfile::TempDir,
}

fn dirs() -> Dirs {
    Dirs {
        repo: tempfile::tempdir().unwrap(),
        other: tempfile::tempdir().unwrap(),
    }
}

fn removal(repo: &Path) -> Removal {
    Removal {
        path: repo.to_path_buf(),
        target: Target::Plain,
        warrant: Warrant::Confirmed,
    }
}

fn remains(report: &Report) -> Vec<&str> {
    report
        .lines
        .iter()
        .filter(|l| matches!(l.fate, Fate::Remains(_)))
        .map(|l| l.what.as_str())
        .collect()
}

/// The TUI is stopped first, then exactly the panes clank launched for
/// the repo (in any session) and the adopted agent pane it recorded
/// owning, then the monitor, then the repo is removed. The unrelated pane
/// in the repo's tab, the other repo's tab and the plain shell stay.
#[test]
fn it_closes_only_what_it_proves_is_the_repos() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    assert_eq!(remains(&report), Vec::<&str>::new(), "{:?}", report.lines);
    let mut closed = io.closed();
    closed.sort();
    assert_eq!(
        closed,
        [
            "elsewhere/terminal_1",
            "work/terminal_1",
            "work/terminal_2",
            "work/terminal_3"
        ]
    );
    let tui = io.position("stop tui").unwrap();
    let monitor = io.position("stop monitor").unwrap();
    let remove = io
        .effects
        .iter()
        .position(|e| e.starts_with("remove "))
        .unwrap();
    for (at, e) in io.effects.iter().enumerate() {
        if e.starts_with("close ") {
            assert!(tui < at && at < monitor, "{:?}", io.effects);
        }
    }
    assert!(monitor < remove, "{:?}", io.effects);
    let left: Vec<u32> = io
        .panes
        .iter()
        .filter(|p| p.session == "work")
        .map(|p| p.id)
        .collect();
    assert_eq!(left, [4, 5, 6, 7]);
}

/// A second close finds nothing running, does nothing, and succeeds.
#[test]
fn closing_again_finds_nothing() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    close(d.repo.path(), None, &mut io);
    io.effects.clear();
    let report = close(d.repo.path(), None, &mut io);
    assert!(io.effects.is_empty(), "{:?}", io.effects);
    assert!(
        report.lines.iter().all(|l| l.fate == Fate::Absent),
        "{:?}",
        report.lines
    );
}

/// A pane zellij will not close is reported; the monitor its agent's
/// waits would restart keeps running, and nothing is removed.
#[test]
fn a_pane_that_will_not_close_refuses_removal() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.stuck.push("work/terminal_2".into());
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    assert!(
        remains(&report).iter().any(|w| w.contains("terminal_2")),
        "{:?}",
        report.lines
    );
    assert!(remains(&report).contains(&"monitor"), "{:?}", report.lines);
    assert_eq!(io.position("stop monitor"), None);
    assert!(!io.effects.iter().any(|e| e.starts_with("remove ")));
    assert!(report.not_removed.is_some());
}

/// The TUI's pane can close itself as the TUI exits, so zellij refusing
/// to close a pane no longer listed is the pane gone, not a failure.
#[test]
fn a_refused_close_of_a_pane_already_gone_is_gone() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.vanished.push("work/terminal_1".into());
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    assert_eq!(remains(&report), Vec::<&str>::new(), "{:?}", report.lines);
    assert!(io.effects.iter().any(|e| e.starts_with("remove ")));
}

/// A pane zellij accepted closing but still lists is still running; so
/// is a pane clank launched for the repo that appeared meanwhile.
#[test]
fn a_pane_still_listed_after_closing_is_still_running() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.lingering.push("work/terminal_3".into());
    io.late = Some(Pane {
        session: "work",
        id: 9,
        tab: 0,
        title: String::new(),
        command: format!("clank agent start rev --repo {}", d.repo.path().display()),
    });
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    let left = remains(&report);
    assert!(left.iter().any(|w| w.contains("terminal_3")), "{left:?}");
    assert!(left.iter().any(|w| w.contains("terminal_9")), "{left:?}");
    assert_eq!(io.position("stop monitor"), None);
    assert!(report.not_removed.is_some());
}

/// A TUI whose pid cannot be proven to be the holder is not signalled,
/// and no pane is closed under the reconciler that would reopen it.
#[test]
fn an_unproven_tui_stops_nothing() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.tui = Holding::Unproven("pid 4242 is no longer the process recorded".into());
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    assert!(io.effects.is_empty(), "{:?}", io.effects);
    assert!(remains(&report).contains(&"TUI"), "{:?}", report.lines);
    assert!(report.not_removed.is_some());
}

/// A TUI that survives TERM and KILL leaves every pane open.
#[test]
fn a_tui_that_will_not_exit_leaves_the_panes() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.tui_stops = Retirement::StillRunning;
    let report = close(d.repo.path(), None, &mut io);
    assert_eq!(io.effects, ["stop tui"]);
    assert!(report.remaining() > 1, "{:?}", report.lines);
}

/// A pane in the repo's tab titled as a roster agent clank never recorded
/// opening is left open and reported.
#[test]
fn a_pane_clank_never_owned_is_left_open() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.owned.as_mut().unwrap().remove("codex");
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    assert!(
        !io.closed().contains(&"work/terminal_3"),
        "{:?}",
        io.effects
    );
    assert!(
        remains(&report).iter().any(|w| w.contains("terminal_3")),
        "{:?}",
        report.lines
    );
    assert!(report.not_removed.is_some());
}

/// The pane running `clank close` is never closed by it.
#[test]
fn the_callers_own_pane_is_left_open() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.caller = CallerIdentity::Pane {
        session: Session::fixture("work").endpoint().clone(),
        pane_id: "terminal_2".into(),
    };
    let report = close(d.repo.path(), None, &mut io);
    assert!(
        !io.closed().contains(&"work/terminal_2"),
        "{:?}",
        io.effects
    );
    assert!(
        remains(&report).iter().any(|w| w.contains("terminal_2")),
        "{:?}",
        report.lines
    );
}

/// A session that did not answer may hold the repo's panes.
#[test]
fn an_unanswered_session_refuses_removal() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.unanswered.push("`stale`".into());
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    assert!(
        report
            .lines
            .iter()
            .any(|l| matches!(&l.fate, Fate::Remains(why) if why.contains("stale"))),
        "{:?}",
        report.lines
    );
    refused_entirely(&report, &io);
}

/// A Claude session still in the background is an agent still running,
/// and one that could not be looked at is not known gone: either way the
/// monitor stays, and nothing is removed.
#[test]
fn a_background_agent_running_or_unseen_keeps_the_monitor() {
    for unseen in [false, true] {
        let d = dirs();
        let mut io = Fake::team(d.repo.path(), d.other.path());
        let found = (
            "agent `boss`'s Claude session".to_string(),
            "why".to_string(),
        );
        match unseen {
            true => io.background.unknown.push(found),
            false => io.background.running.push(found),
        }
        let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
        refused_entirely(&report, &io);
    }
}

/// A roster or pane-ownership record that cannot be read leaves the
/// repo's adopted agent pane unidentified: reported, not passed.
#[test]
fn an_unreadable_label_record_refuses_removal() {
    for roster in [false, true] {
        let d = dirs();
        let mut io = Fake::team(d.repo.path(), d.other.path());
        match roster {
            true => io.roster = Err("malformed".into()),
            false => io.owned = Err("malformed".into()),
        }
        let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
        assert!(
            remains(&report).contains(&"this repo's agent panes"),
            "{:?}",
            report.lines
        );
        assert!(
            !io.closed().contains(&"work/terminal_3"),
            "{:?}",
            io.effects
        );
        refused_entirely(&report, &io);
    }
}

mod background {
    use super::*;
    use crate::agent_env::Stated;
    use crate::agent_store::identity::Scan;
    use crate::cli::session_holder::{ClaudeQuery, ClaudeSession, parse_claude_agents_strictly};
    use crate::cli::teams_config::{AgentDescription, RegisteredMember, RegisteredSet, RosterRole};
    use clank_core::agent_config::{LaunchConfig, Session as Bound};
    use clank_core::ids::{AgentLabel, SessionId};
    use clank_core::vocab::Tool;

    const BOSS: &str = "01a16cdd-5f28-7bd2-b895-7122737638ce";
    const REV: &str = "01a16cfb-9a15-7801-a3de-671cc0308ebb";

    fn label(s: &str) -> AgentLabel {
        AgentLabel::parse(s).unwrap()
    }

    fn bound(pairs: &[(&str, &str, Tool)]) -> Result<Scan, String> {
        Ok(Scan {
            bindings: pairs
                .iter()
                .map(|(name, id, tool)| {
                    (
                        label(name),
                        Bound {
                            id: SessionId::parse(id).unwrap(),
                            tool: *tool,
                            updated_at: String::new(),
                            transcript: None,
                        },
                    )
                })
                .collect(),
            unreadable: None,
        })
    }

    fn claude(launch: Option<LaunchConfig>) -> AgentDescription {
        AgentDescription {
            tool: Tool::Claude,
            launch,
            initial_prompt: None,
        }
    }

    fn home(dir: &str) -> Option<LaunchConfig> {
        Some(LaunchConfig {
            env: [("HOME".to_string(), dir.to_string())].into(),
            ..LaunchConfig::default()
        })
    }

    /// `boss` (master) and `rev`, each under its own launch.
    fn roster(
        boss: Option<LaunchConfig>,
        rev: Option<LaunchConfig>,
    ) -> Result<Option<RegisteredSet>, String> {
        Ok(Some(RegisteredSet {
            master: label("boss"),
            master_desc: claude(boss),
            members: vec![RegisteredMember {
                label: label("rev"),
                desc: claude(rev),
                role: RosterRole::Commit,
            }],
        }))
    }

    fn background_of(id: &str) -> ClaudeSession {
        ClaudeSession {
            kind: "background".into(),
            session_id: id.into(),
            id: Some("1f47fd71".into()),
        }
    }

    /// A caller in `cwd` whose HOME is `home`.
    fn caller(home: &Path, cwd: &Path) -> Stated {
        Stated::saying(&[("HOME", &home.to_string_lossy())]).at(home, cwd)
    }

    /// Runs the look with real queries for `repo` and `answer` standing in
    /// for Claude, recording each query asked.
    fn observe(
        repo: &Path,
        env: &Stated,
        scan: Result<Scan, String>,
        roster: Result<Option<RegisteredSet>, String>,
        answer: impl Fn(&ClaudeQuery) -> Result<Vec<ClaudeSession>, String>,
    ) -> (Background, Vec<ClaudeQuery>) {
        let mut asked = Vec::new();
        let seen = observe_background(
            scan,
            roster,
            |launch| ClaudeQuery::of_agent(repo, launch, env),
            |query| {
                asked.push(query.clone());
                answer(query)
            },
        );
        (seen, asked)
    }

    fn counts(seen: &Background) -> (usize, usize) {
        (seen.running.len(), seen.unknown.len())
    }

    /// An empty listing that ran is evidence nothing is left; a failed or
    /// invalid listing, a binding or roster that cannot be read, a binding
    /// off the roster, or a caller with no HOME is not.
    #[test]
    fn only_a_listing_that_ran_says_no_session_is_left() {
        let repo = tempfile::tempdir().unwrap();
        let env = caller(Path::new("/home/me"), Path::new("/elsewhere"));
        let boss = || bound(&[("boss", BOSS, Tool::Claude)]);
        let run = |scan, roster, answer: Result<Vec<ClaudeSession>, String>| {
            counts(&observe(repo.path(), &env, scan, roster, |_| answer.clone()).0)
        };
        assert_eq!(run(boss(), roster(None, None), Ok(Vec::new())), (0, 0));
        assert_eq!(
            run(boss(), roster(None, None), Ok(vec![background_of(BOSS)])),
            (1, 0)
        );
        assert_eq!(
            run(boss(), roster(None, None), Err("exited 1".into())),
            (0, 1)
        );
        assert_eq!(
            run(
                boss(),
                roster(None, None),
                parse_claude_agents_strictly(b"'claude agents' requires an interactive terminal")
            ),
            (0, 1)
        );
        assert_eq!(run(boss(), Err("malformed".into()), Ok(Vec::new())), (0, 1));
        assert_eq!(run(boss(), Ok(None), Ok(Vec::new())), (0, 1));
        assert_eq!(
            run(Err("unreadable".into()), roster(None, None), Ok(Vec::new())),
            (0, 1)
        );
        let mut unreadable = boss().unwrap();
        unreadable.unreadable = Some(anyhow::anyhow!("bad state.json"));
        assert_eq!(
            run(Ok(unreadable), roster(None, None), Ok(Vec::new())),
            (0, 1)
        );
        assert_eq!(
            run(
                bound(&[("boss", BOSS, Tool::Codex)]),
                roster(None, None),
                Err("never asked".into())
            ),
            (0, 0)
        );
        let homeless = Stated::default();
        let (seen, asked) = observe(repo.path(), &homeless, boss(), roster(None, None), |_| {
            Ok(Vec::new())
        });
        assert_eq!(counts(&seen), (0, 1));
        assert!(asked.is_empty());
    }

    /// Two agents on one executable with their own HOMEs are asked apart,
    /// each in its own store: the session running in `rev`'s store is found
    /// though `boss`'s store, asked first, is empty.
    #[test]
    fn each_profile_is_asked_in_its_own_store() {
        let repo = tempfile::tempdir().unwrap();
        let env = caller(Path::new("/home/me"), Path::new("/elsewhere"));
        let rev_home = repo.path().join(".rev-home");
        let (seen, asked) = observe(
            repo.path(),
            &env,
            bound(&[("boss", BOSS, Tool::Claude), ("rev", REV, Tool::Claude)]),
            roster(home("/profiles/boss"), home(".rev-home")),
            |query| match query
                == &ClaudeQuery::of_agent(repo.path(), home(".rev-home").as_ref(), &env).unwrap()
            {
                true => Ok(vec![background_of(REV)]),
                false => Ok(Vec::new()),
            },
        );
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert_eq!(seen.running.len(), 1, "{seen:?}");
        assert!(seen.running[0].0.contains(REV), "{seen:?}");
        let rev = format!("{asked:?}");
        assert!(
            rev.contains(&rev_home.to_string_lossy().to_string()),
            "{rev}"
        );
    }

    /// An agent whose profile empties CLAUDE_CONFIG_DIR runs in Claude's
    /// default store under HOME, whatever the caller's own names: its
    /// session there is found, and holds the repo.
    #[test]
    fn an_emptied_config_dir_is_asked_in_the_default_store() {
        let repo = tempfile::tempdir().unwrap();
        let env = Stated::saying(&[("HOME", "/home/me"), ("CLAUDE_CONFIG_DIR", "/caller/cfg")])
            .at(Path::new("/home/me"), Path::new("/elsewhere"));
        let emptied = Some(LaunchConfig {
            env: [("CLAUDE_CONFIG_DIR".to_string(), String::new())].into(),
            ..LaunchConfig::default()
        });
        let (seen, asked) = observe(
            repo.path(),
            &env,
            bound(&[("boss", BOSS, Tool::Claude)]),
            roster(emptied, None),
            |query| match query.var("HOME") == Some("/home/me")
                && query.var("CLAUDE_CONFIG_DIR").is_none()
                && query.removes("CLAUDE_CONFIG_DIR")
            {
                true => Ok(vec![background_of(BOSS)]),
                false => Ok(Vec::new()),
            },
        );
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(counts(&seen), (1, 0));
    }

    /// A relative profile HOME names the store under the target repo, not
    /// under the caller's directory, and a profile with none takes the
    /// caller's HOME; equal profiles share one query.
    #[test]
    fn a_relative_profile_is_the_target_repos() {
        let repo = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let env = caller(Path::new("/home/me"), cwd.path());
        let query = ClaudeQuery::of_agent(repo.path(), home(".h").as_ref(), &env).unwrap();
        let shown = format!("{query:?}");
        assert!(
            shown.contains(&repo.path().join(".h").to_string_lossy().to_string()),
            "{shown}"
        );
        assert!(
            !shown.contains(&cwd.path().to_string_lossy().to_string()),
            "{shown}"
        );
        let inherited = format!(
            "{:?}",
            ClaudeQuery::of_agent(repo.path(), None, &env).unwrap()
        );
        assert!(inherited.contains("/home/me"), "{inherited}");

        let (seen, asked) = observe(
            repo.path(),
            &env,
            bound(&[("boss", BOSS, Tool::Claude), ("rev", REV, Tool::Claude)]),
            roster(home(".h"), home(".h")),
            |_| Ok(vec![background_of(REV)]),
        );
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(counts(&seen), (1, 0));
    }
}

/// The ids `kill` reads as more than one process, this process, a birth
/// that was never recorded or this build cannot read, and a birth that is
/// no longer the one at the pid: none of them proves anything.
#[test]
fn only_a_recorded_birth_still_at_its_pid_is_proven() {
    let t = Some(token(9));
    for pid in [-1, 0, 1] {
        assert!(Proven::new(pid, t.clone(), t.clone()).is_err(), "{pid}");
    }
    let me = std::process::id() as i32;
    assert!(Proven::new(me, t.clone(), t.clone()).is_err());
    assert!(Proven::new(4242, None, t.clone()).is_err());
    assert!(
        Proven::new(
            4242,
            Some(ProcToken::Unrecognised),
            Some(ProcToken::Unrecognised)
        )
        .is_err()
    );
    assert!(Proven::new(4242, t.clone(), Some(token(10))).is_err());
    assert!(Proven::new(4242, t.clone(), None).is_err());
    assert!(Proven::new(4242, t.clone(), t).is_ok());
}

#[test]
fn only_a_clank_tui_command_line_is_a_tui() {
    let argv = |s: &str| -> Vec<std::ffi::OsString> { s.split(' ').map(Into::into).collect() };
    assert!(is_tui_argv(&argv("/usr/local/bin/clank tui --repo /r")));
    assert!(!is_tui_argv(&argv("clank status --repo /r")));
    assert!(!is_tui_argv(&argv("vim tui")));
    assert!(!is_tui_argv(&argv("clank monitor start --repo /r")));
}

/// A git repo set up as a clank repo, with one commit.
fn clank_repo(dir: &Path) {
    crate::git_plumbing::init_repo(dir).unwrap();
    std::fs::write(dir.join("f"), "x").unwrap();
    crate::cli::agent::add_repo_roster_agent(
        dir,
        &clank_core::ids::AgentLabel::parse("boss").unwrap(),
        crate::cli::teams_config::AgentDescription {
            tool: clank_core::vocab::Tool::Codex,
            launch: None,
            initial_prompt: None,
        },
        crate::cli::teams_config::RosterRole::Master,
    )
    .unwrap();
    crate::git_plumbing::stage(dir, ".").unwrap();
    // The committer is named here: CI has no git identity of its own.
    let committed = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "--quiet",
            "-m",
            "one",
        ])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(committed.success());
}

fn canonical(p: &Path) -> PathBuf {
    dunce::canonicalize(p).unwrap()
}

fn away(home: &Path) -> Here {
    Here {
        home: Some(canonical(home)),
        cwd: canonical(home),
    }
}

/// Every target `--rm` must refuse, refused before anything is closed.
#[test]
fn removal_refuses_what_it_must_not_delete() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    clank_repo(&repo);
    let here = away(&home);

    let link = root.path().join("link");
    std::os::unix::fs::symlink(&repo, &link).unwrap();
    let err = removal_target(&link, &here, true).unwrap_err();
    assert!(format!("{err}").contains("symlink"), "{err}");

    let err = removal_target(Path::new("/"), &here, true).unwrap_err();
    assert!(format!("{err}").contains("root"), "{err}");

    let err = removal_target(root.path(), &here, true).unwrap_err();
    assert!(format!("{err}").contains("home"), "{err}");

    let inside = Here {
        home: Some(canonical(&home)),
        cwd: canonical(&repo),
    };
    let err = removal_target(&repo, &inside, true).unwrap_err();
    assert!(format!("{err}").contains("runs inside"), "{err}");

    let homeless = Here {
        home: None,
        cwd: canonical(&home),
    };
    let err = removal_target(&repo, &homeless, true).unwrap_err();
    assert!(format!("{err}").contains("HOME is unset"), "{err}");

    let plain = root.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    crate::git_plumbing::init_repo(&plain).unwrap();
    let err = removal_target(&plain, &here, true).unwrap_err();
    assert!(format!("{err}").contains("not a clank repo"), "{err}");

    let err = removal_target(&repo.join(".clank"), &here, true).unwrap_err();
    assert!(format!("{err}").contains("not the root"), "{err}");

    let err = removal_target(&repo, &here, false).unwrap_err();
    assert!(format!("{err}").contains("--yes"), "{err}");
    let confirmed = removal_target(&repo, &here, true).unwrap();
    assert_eq!(
        (confirmed.target, confirmed.warrant),
        (Target::Plain, Warrant::Confirmed)
    );
    assert!(repo.exists());
}

/// A repository `clank spawn` made is deleted without `--yes` while its
/// team has added nothing to it. Once the team has work there, uncommitted
/// or committed, it needs `--yes`, and a removal decided before the work
/// appeared refuses at the last moment.
#[test]
fn a_spawned_team_is_removed_unconfirmed_only_while_it_holds_nothing_new() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    use crate::cli::spawn::tests::{World, spawned};
    let untouched = World::new();
    let dest = runtime.block_on(spawned(&untouched));
    let target = removal_target(&dest, &away(&untouched.home), false).unwrap();
    assert!(
        matches!(
            (&target.target, &target.warrant),
            (Target::Plain, Warrant::Created(_))
        ),
        "{target:?}"
    );
    remove(&target, &AllGone(())).unwrap();
    assert!(!dest.exists());

    let worked = World::new();
    let dest = runtime.block_on(spawned(&worked));
    let here = away(&worked.home);
    let decided = removal_target(&dest, &here, false).unwrap();
    std::fs::write(dest.join("draft.md"), "half done").unwrap();
    let err = removal_target(&dest, &here, false).unwrap_err();
    assert!(format!("{err}").contains("added work"), "{err}");
    crate::git_plumbing::commit_paths_as(
        &dest,
        &["draft.md"],
        "the team's work",
        &crate::cli::spawn::tests::ident(),
    )
    .unwrap();
    let err = removal_target(&dest, &here, false).unwrap_err();
    assert!(format!("{err}").contains("added work"), "{err}");
    let err = remove(&decided, &AllGone(())).unwrap_err();
    assert!(format!("{err}").contains("--yes"), "{err}");
    assert!(dest.join("draft.md").exists());
    let confirmed = removal_target(&dest, &here, true).unwrap();
    assert_eq!(confirmed.warrant, Warrant::Confirmed);
    remove(&confirmed, &AllGone(())).unwrap();
    assert!(!dest.exists());
}

/// Work a spawned team kept anywhere but HEAD withholds the proof that
/// clank made the repository and nothing more: a branch of its own with
/// HEAD back on the seed, a stash, a tag, or a commit reset away and
/// left only in the reflog. Each needs `--yes`.
#[test]
fn work_a_spawned_team_kept_off_head_needs_yes() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    use crate::cli::spawn::tests::{World, spawned};
    let git = |repo: &Path, args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
            .arg(repo)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    type Hiding<'a> = (&'static str, &'a dyn Fn(&Path));
    let hidings: [Hiding; 4] = [
        ("a branch", &|dest| {
            let home = crate::git_io::current_branch_at(dest).unwrap().unwrap();
            git(dest, &["checkout", "--quiet", "-b", "side"]);
            std::fs::write(dest.join("finding.md"), "found it").unwrap();
            git(dest, &["add", "finding.md"]);
            git(dest, &["commit", "--quiet", "-m", "finding"]);
            git(dest, &["checkout", "--quiet", &home]);
        }),
        ("a stash", &|dest| {
            std::fs::write(dest.join("PROMPT.md"), "half an answer").unwrap();
            git(dest, &["stash", "--quiet"]);
        }),
        ("a tag", &|dest| git(dest, &["tag", "v1"])),
        ("a reset", &|dest| {
            let seed = crate::git_io::rev_parse_head(dest).unwrap().unwrap();
            std::fs::write(dest.join("finding.md"), "found it").unwrap();
            git(dest, &["add", "finding.md"]);
            git(dest, &["commit", "--quiet", "-m", "finding"]);
            git(dest, &["reset", "--quiet", "--hard", seed.as_str()]);
        }),
    ];
    for (what, hide) in hidings {
        let world = World::new();
        let dest = runtime.block_on(spawned(&world));
        let here = away(&world.home);
        let decided = removal_target(&dest, &here, false).unwrap();
        let seed = crate::git_io::rev_parse_head(&dest).unwrap().unwrap();
        hide(&dest);
        assert_eq!(
            crate::git_io::rev_parse_head(&dest).unwrap().unwrap(),
            seed,
            "{what}: HEAD is back on the seed"
        );
        assert!(crate::git_io::working_tree_clean(&dest).unwrap(), "{what}");
        let err = removal_target(&dest, &here, false).unwrap_err();
        assert!(format!("{err}").contains("--yes"), "{what}: {err}");
        let err = remove(&decided, &AllGone(())).unwrap_err();
        assert!(format!("{err}").contains("--yes"), "{what}: {err}");
        assert!(dest.exists(), "{what}");
    }
}

fn on_roster(dir: &Path) {
    crate::cli::agent::add_repo_roster_agent(
        dir,
        &clank_core::ids::AgentLabel::parse("boss").unwrap(),
        crate::cli::teams_config::AgentDescription {
            tool: clank_core::vocab::Tool::Codex,
            launch: None,
            initial_prompt: None,
        },
        crate::cli::teams_config::RosterRole::Master,
    )
    .unwrap();
}

fn deregistered_keeping_its_branch(main: &Path, fork: &Path, branch: &str) {
    assert!(!fork.exists());
    let listed = crate::git_plumbing::worktree_list_porcelain(main).unwrap();
    assert!(!listed.contains(branch), "{listed}");
    assert!(crate::git_io::branch_tip(main, branch).is_some());
}

/// A worktree made by hand on a branch is found as a fork, but nothing
/// says clank made it, so it needs `--yes`; so does one whose record
/// names another fork. Confirmed, it is removed through git, which
/// deregisters it and keeps its branch. Its main checkout, which has it
/// as a linked worktree, is refused.
#[test]
fn a_worktree_clank_did_not_record_making_needs_yes() {
    let root = tempfile::tempdir().unwrap();
    let main = root.path().join("main");
    std::fs::create_dir_all(&main).unwrap();
    clank_repo(&main);
    let fork = root.path().join("spike");
    let head = crate::git_io::rev_parse_head(&main).unwrap().unwrap();
    crate::git_plumbing::worktree_add(&main, "spike", &fork, head.as_str()).unwrap();
    on_roster(&fork);
    let here = away(root.path());

    let err = removal_target(&main, &here, true).unwrap_err();
    assert!(format!("{err}").contains("linked worktrees"), "{err}");

    let err = removal_target(&fork, &here, false).unwrap_err();
    assert!(format!("{err}").contains("--yes"), "{err}");
    std::fs::write(
        crate::cli::fork::fork_descriptor_path(&fork),
        serde_json::json!({
            "kind": "worktree",
            "source": canonical(&main),
            "branch": "other",
            "base": head.as_str(),
        })
        .to_string(),
    )
    .unwrap();
    let err = removal_target(&fork, &here, false).unwrap_err();
    assert!(format!("{err}").contains("--yes"), "{err}");

    let target = removal_target(&fork, &here, true).unwrap();
    assert!(
        matches!(&target.target, Target::Fork(d) if d.name == "spike"),
        "{target:?}"
    );
    assert_eq!(target.warrant, Warrant::Confirmed);
    remove(&target, &AllGone(())).unwrap();
    deregistered_keeping_its_branch(&main, &fork, "spike");
}

/// A worktree `clank fork create` made carries its record, so it is
/// removed without `--yes`, through git.
#[test]
fn a_fork_clank_recorded_making_is_removed_unconfirmed() {
    let root = tempfile::tempdir().unwrap();
    let main = root.path().join("main");
    std::fs::create_dir_all(&main).unwrap();
    clank_repo(&main);
    let args = crate::cli::ForkCreateArgs {
        name: Some("spike".into()),
        fresh: true,
        source: Some(main.clone()),
        pr: None,
        branch: None,
        path: None,
        clone: false,
        team: None,
        drafts: Vec::new(),
        prompt: None,
        no_open: true,
    };
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let fork = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(crate::cli::fork::run_fork(&args, Some(&home)))
        .unwrap();
    let target = removal_target(&fork, &away(&home), false).unwrap();
    assert!(matches!(target.warrant, Warrant::Created(_)), "{target:?}");
    remove(&target, &AllGone(())).unwrap();
    deregistered_keeping_its_branch(&main, &fork, "spike");
}

fn refused_entirely(report: &Report, io: &Fake) {
    assert_eq!(io.position("stop monitor"), None, "{:?}", io.effects);
    assert!(!io.effects.iter().any(|e| e.starts_with("remove ")));
    assert!(report.not_removed.is_some());
}

/// Every look after the plan fails in one of the ways a listing can:
/// what was closed is not known gone, so the monitor stays and nothing is
/// removed, whether zellij accepted each close or refused one.
#[test]
fn a_failed_final_look_proves_nothing_gone() {
    for failure in [Failure::Session, Failure::Listing] {
        for refused in [false, true] {
            let d = dirs();
            let mut io = Fake::team(d.repo.path(), d.other.path());
            io.later_scans = Some(failure);
            if refused {
                io.stuck.push("work/terminal_2".into());
            }
            let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
            let left = remains(&report);
            assert!(left.iter().any(|w| w.contains("terminal_2")), "{left:?}");
            assert!(
                !report
                    .lines
                    .iter()
                    .any(|l| l.what.contains("work") && matches!(l.fate, Fate::Closed(_))),
                "{:?}",
                report.lines
            );
            refused_entirely(&report, &io);
        }
    }
}

/// With nothing of the repo's to close, a final look that fails still
/// certifies nothing.
#[test]
fn a_failed_final_look_with_nothing_closed_proves_nothing() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    let repo = d.repo.path().display().to_string();
    io.panes.retain(|p| !p.command.contains(&repo));
    io.tui = Holding::Free;
    io.later_scans = Some(Failure::Listing);
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    assert!(remains(&report).contains(&"zellij"), "{:?}", report.lines);
    refused_entirely(&report, &io);
}

/// Two TUI panes of the repo leave its tab unknown, so an agent pane
/// clank adopted there cannot be found: that is reported, not passed.
#[test]
fn a_tab_that_cannot_be_told_refuses_removal() {
    let d = dirs();
    let mut io = Fake::team(d.repo.path(), d.other.path());
    io.panes.push(Pane {
        session: "elsewhere",
        id: 2,
        tab: 0,
        title: String::new(),
        command: format!("clank tui --repo {}", d.repo.path().display()),
    });
    let report = close(d.repo.path(), Some(&removal(d.repo.path())), &mut io);
    assert!(
        remains(&report).contains(&"this repo's tab"),
        "{:?}",
        report.lines
    );
    assert!(
        !io.closed().contains(&"work/terminal_3"),
        "{:?}",
        io.effects
    );
    refused_entirely(&report, &io);
}
