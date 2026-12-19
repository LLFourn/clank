//! What `clank attend --child` reads of the repository it attends, and
//! what the attending agent is told of it.
//!
//! The child is read as any reader reads it: its refs and fold (what
//! `clank wait --for` observes), its agents' published states (what
//! `clank status --repo` shows) and its blocks. Nothing in the child is
//! acknowledged, and only its fold cache is written, as `clank wait --for`
//! writes it. What the agent is told is a message in its own
//! inbox, owed until it acks it, so it reaches the agent through whatever
//! carries its wakes.

use std::path::{Path, PathBuf};

use clank_core::ids::AgentLabel;
use clank_core::turn_policy::{ChildMark, ChildTarget, Message, Stall, Until};
use clank_core::wait::WaitItem;

/// The child `raw` names, canonical, or why `parent` cannot attend it.
pub(crate) fn resolve(parent: &Path, raw: &Path) -> anyhow::Result<PathBuf> {
    let child = crate::cli::resolve_repo(Some(raw))
        .map_err(|e| anyhow::anyhow!("`{}` cannot be attended: {e}", raw.display()))?;
    let parent = dunce::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    anyhow::ensure!(
        child != parent,
        "`{}` is this repository; attend another",
        child.display()
    );
    anyhow::ensure!(
        crate::git_io::discover_work_dir(&child)?.is_some(),
        "`{}` is not in a git repository",
        child.display()
    );
    anyhow::ensure!(
        child.join(".clank").is_dir(),
        "`{}` has no `.clank`: no clank team works there, so nothing it does could be seen",
        child.display()
    );
    Ok(child)
}

/// Where `child` stands now, as an attendance `author` in `parent`
/// declares now marks it: its HEAD, its finished plans, and the messages
/// from it already in `author`'s inbox.
pub(crate) fn mark(parent: &Path, author: &AgentLabel, child: &Path) -> anyhow::Result<ChildMark> {
    let state =
        crate::rebuild::rebuild_repo_sync_with_policy(child, crate::rebuild::CachePolicy::Use)
            .map_err(|e| anyhow::anyhow!("failed to fold `{}`: {e}", child.display()))?;
    let mut mark = crate::cli::wait::ObserverBaseline::mark(&state);
    let target = ChildTarget {
        repo: child.display().to_string(),
        until: Until::Reply,
        mark: ChildMark::default(),
    };
    let pending = crate::inbox::pending(parent, author);
    mark.replies = messages(pending.iter())
        .into_iter()
        .filter(|m| target.answered_by(m))
        .map(|m| m.handle.to_string())
        .collect();
    Ok(mark)
}

/// The messages among `items`, as a reply is told apart by them.
pub(crate) fn messages<'a>(items: impl Iterator<Item = &'a WaitItem>) -> Vec<Message<'a>> {
    items
        .filter_map(|item| match item {
            WaitItem::Message {
                from, repo, handle, ..
            } => Some(Message {
                from_agent: from.is_some(),
                repo: repo.as_deref(),
                handle,
            }),
            _ => None,
        })
        .collect()
}

/// One attendance on a child, as its watcher holds it: whose, in which
/// session, by which watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Watched {
    pub(crate) author: AgentLabel,
    pub(crate) session: clank_core::SessionId,
    pub(crate) watch: clank_core::turn_policy::WatchId,
    pub(crate) name: String,
    pub(crate) target: ChildTarget,
    pub(crate) told: Vec<String>,
}

/// What one look at a child saw, measured against its attendance's mark
/// and nothing else: the look tells nobody anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The event that ends the attendance, as `clank wait --for` reports it.
    pub(crate) end: Option<WaitItem>,
    pub(crate) stalls: Vec<Stall>,
    /// Why the child can no longer be watched, if it cannot.
    pub(crate) gone: Option<String>,
    /// When the soonest start in the child still awaiting its check-in
    /// falls due: nothing in the child changes when a start fails, so the
    /// watch looks again then.
    pub(crate) next_due: Option<std::time::SystemTime>,
}

/// Look at `target`'s child once. `lost` is why its watch stopped, if it
/// did: the look is its last.
pub(crate) fn observe(target: &ChildTarget, lost: Option<&str>) -> Observed {
    match look(Path::new(&target.repo), target) {
        Ok(seen) => Observed {
            end: seen.end,
            stalls: seen.stalls,
            gone: lost.map(str::to_string),
            next_due: seen.next_due,
        },
        Err(why) => Observed {
            end: None,
            stalls: Vec::new(),
            gone: Some(why),
            next_due: None,
        },
    }
}

/// What the agent is to be told of `observed`, and what its attendance
/// records once it has been.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tell {
    /// The messages, in the order they are written.
    pub(crate) bodies: Vec<String>,
    /// The stall episodes told, from here on.
    pub(crate) told: Vec<String>,
    /// The attendance's end is among them: what it waited for happened, or
    /// the child can no longer be watched.
    pub(crate) ended: bool,
}

/// What is new in `observed` for `watched`: each stall not yet told, then
/// its end.
pub(crate) fn tell(watched: &Watched, observed: &Observed) -> Tell {
    let (fresh, told) = clank_core::turn_policy::untold(&watched.told, &observed.stalls);
    let mut bodies = Vec::new();
    if !fresh.is_empty() {
        bodies.push(stalled(watched, &fresh));
    }
    let end = match (&observed.end, &observed.gone) {
        (Some(end), _) => Some(ended(watched, end)),
        (None, Some(why)) => Some(gone(watched, why)),
        (None, None) => None,
    };
    let ended = end.is_some();
    bodies.extend(end);
    Tell {
        bodies,
        told,
        ended,
    }
}

/// Write `bodies` to `watched`'s agent in `parent`, in order, if
/// `authorized` still says so once nothing else can write its messages:
/// whether they were written.
pub(crate) fn write(
    parent: &Path,
    watched: &Watched,
    bodies: &[String],
    authorized: impl FnOnce() -> bool,
) -> anyhow::Result<bool> {
    crate::inbox::deliver_about_while(
        parent,
        &watched.author,
        Path::new(&watched.target.repo),
        &crate::age::now_rfc3339(),
        bodies,
        authorized,
    )
}

/// What a look came to once told: [`observe`], [`tell`] and [`write`] in
/// one, as the monitor does them across its loop.
#[cfg(test)]
pub(crate) fn round(parent: &Path, watched: &Watched, lost: Option<&str>) -> anyhow::Result<Tell> {
    let tell = tell(watched, &observe(&watched.target, lost));
    write(parent, watched, &tell.bodies, || true)?;
    Ok(tell)
}

/// What a look at the child saw.
struct Seen {
    end: Option<WaitItem>,
    stalls: Vec<Stall>,
    next_due: Option<std::time::SystemTime>,
}

/// The child as it stands against `target`'s mark, or why it can no longer
/// be watched.
fn look(child: &Path, target: &ChildTarget) -> Result<Seen, String> {
    if !child.is_dir() {
        return Err("it is gone".into());
    }
    if !child.join(".clank").is_dir() {
        return Err("it no longer has a `.clank`".into());
    }
    match crate::git_io::discover_work_dir(child) {
        Ok(Some(_)) => {}
        Ok(None) => return Err("it is no longer a git repository".into()),
        Err(e) => return Err(format!("its repository cannot be read: {e:#}")),
    }
    let (mut stalls, next_due) = starts(child, time::OffsetDateTime::now_utc());
    stalls.extend(self::stalls(child));
    Ok(Seen {
        end: end_of(child, target)?,
        stalls,
        next_due,
    })
}

/// The end `target` waits for, if its child shows it: the first commit or
/// finish since its mark, as `clank wait --for` observes one.
fn end_of(child: &Path, target: &ChildTarget) -> Result<Option<WaitItem>, String> {
    let event = match target.until {
        Until::Commit => crate::cli::WaitFor::Commit,
        Until::Finished => crate::cli::WaitFor::Finished,
        Until::Reply => return Ok(None),
    };
    let state =
        crate::rebuild::rebuild_repo_sync_with_policy(child, crate::rebuild::CachePolicy::Use)
            .map_err(|e| format!("its fold failed: {e}"))?;
    let baseline = crate::cli::wait::ObserverBaseline::of_mark(&target.mark);
    Ok(
        crate::cli::wait::observe_events(&baseline, child, &state, event)
            .into_iter()
            .next(),
    )
}

/// Each of the child's agents whose start failed at `now`, and when the
/// soonest start still awaiting its check-in falls due.
fn starts(child: &Path, now: time::OffsetDateTime) -> (Vec<Stall>, Option<std::time::SystemTime>) {
    let mut failed = Vec::new();
    let mut next_due = None;
    for label in crate::agent_store::roster_labels(child).unwrap_or_default() {
        let Ok(Some(attempt)) = crate::agent_store::start_attempt(child, &label) else {
            continue;
        };
        failed.extend(crate::cli::start_check::stall(&label, &attempt, now));
        let due = crate::cli::start_check::due_ahead(&attempt, now);
        next_due = next_due.into_iter().chain(due).min();
    }
    (failed, next_due)
}

/// Every way the child is stuck now, by what its own published state and
/// blocks show: an agent past its deadline whose check-in has not reached
/// it, an agent owed work with nothing connected to take it, no living
/// monitor to wake anyone, and a block waiting for a person.
fn stalls(child: &Path) -> Vec<Stall> {
    let views = crate::agent_store::roster_labels(child)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|label| crate::cli::agent_state::view(child, &label).map(|v| (label, v)))
        .collect();
    stalls_in(
        views,
        crate::cli::block::scan_blocks(child),
        crate::cli::recovery::unix_now(),
    )
}

/// [`stalls`] of these agents' published states and blocks, at `now`. A
/// stale state says nothing of now but that its monitor is gone.
fn stalls_in(
    views: Vec<(AgentLabel, crate::cli::agent_state::View)>,
    blocks: Vec<crate::cli::block::BlockEntry>,
    now: u64,
) -> Vec<Stall> {
    let mut out = Vec::new();
    let mut monitor_gone = false;
    for (label, view) in views {
        if view.stale.is_some() {
            monitor_gone = true;
            continue;
        }
        for attended in &view.state.attending {
            if attended.check_in.as_deref() == Some(crate::cli::turn_custody::CHECK_IN_DUE) {
                out.push(Stall {
                    key: format!("{label}/due/{}/{}", attended.task, attended.at),
                    line: format!(
                        "`{label}` is past its deadline on \"{}\", and its check-in has not \
                         reached it",
                        attended.subject()
                    ),
                });
            }
        }
        if view.alarm(now) == Some(crate::cli::agent_state::Alarm::Unreachable) {
            out.push(Stall {
                key: format!("{label}/unreachable"),
                line: format!("`{label}` is owed work and nothing connected can deliver it"),
            });
        }
    }
    if monitor_gone {
        out.push(Stall {
            key: "monitor".into(),
            line: "its monitor is not running, so nothing wakes its agents".into(),
        });
    }
    for block in blocks {
        if block.pending() {
            out.push(Stall {
                key: format!("block/{}", block.name),
                line: format!("block `{}` waits for a person", block.name),
            });
        }
    }
    out
}

fn short_name(watched: &Watched) -> String {
    Path::new(&watched.target.repo)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| watched.target.repo.clone())
}

fn again(watched: &Watched) -> String {
    use crate::shell_quote::shell_quote;
    format!(
        "`clank attend --child {} --until {}`",
        shell_quote(&watched.target.repo),
        watched.target.until.as_str()
    )
}

fn ended(watched: &Watched, end: &WaitItem) -> String {
    let what = match end {
        WaitItem::ForCommit { sha, subject } => format!("committed {sha} {subject}"),
        WaitItem::ForFinished { plan, sha } => format!("finished plan {plan} at {sha}"),
        other => format!("{other:?}"),
    };
    format!(
        "{}: {what}\n\nYour attendance `{}` on {} ended (until {}). `clank status --repo {}` \
         shows where it stands; {} waits for the next.",
        short_name(watched),
        watched.name,
        watched.target.repo,
        watched.target.until.as_str(),
        crate::shell_quote::shell_quote(&watched.target.repo),
        again(watched),
    )
}

fn stalled(watched: &Watched, stalls: &[&Stall]) -> String {
    let lines: Vec<String> = stalls.iter().map(|s| format!("- {}", s.line)).collect();
    format!(
        "{}: stalled\n\n{}\n\nYour attendance `{}` on {} stands. `clank status --repo {}` shows \
         it; `clank send --repo {} --to <label>` reaches one of its agents.",
        short_name(watched),
        lines.join("\n"),
        watched.name,
        watched.target.repo,
        crate::shell_quote::shell_quote(&watched.target.repo),
        crate::shell_quote::shell_quote(&watched.target.repo),
    )
}

fn gone(watched: &Watched, why: &str) -> String {
    format!(
        "{}: can no longer be watched: {why}\n\nYour attendance `{}` on {} ended. Once it is \
         back, {} attends it again.",
        short_name(watched),
        watched.name,
        watched.target.repo,
        again(watched),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A git repository a clank team works in, with one commit.
    pub(crate) fn clank_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        crate::test_git::init(dir.path());
        std::fs::create_dir_all(dir.path().join(".clank")).unwrap();
        commit(dir.path(), "start");
        dir
    }

    /// A new commit on `repo`'s HEAD: its sha.
    pub(crate) fn commit(repo: &Path, message: &str) -> String {
        let n = std::fs::read_dir(repo).unwrap().count();
        let file = format!("f{n}-{}", message.len());
        std::fs::write(repo.join(&file), message).unwrap();
        crate::test_git::commit_files(repo, &[&file], message)
    }

    fn git(repo: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn parent() -> (tempfile::TempDir, AgentLabel) {
        (
            tempfile::tempdir().unwrap(),
            AgentLabel::parse("boss").unwrap(),
        )
    }

    pub(crate) fn watched(
        parent: &Path,
        author: &AgentLabel,
        child: &Path,
        until: Until,
    ) -> Watched {
        let child = dunce::canonicalize(child).unwrap();
        Watched {
            author: author.clone(),
            session: clank_core::SessionId::parse("session-1").unwrap(),
            watch: 1,
            name: "team".into(),
            target: ChildTarget {
                repo: child.display().to_string(),
                until,
                mark: mark(parent, author, &child).unwrap(),
            },
            told: Vec::new(),
        }
    }

    /// The bodies of what `author` has been told, oldest first.
    pub(crate) fn told(parent: &Path, author: &AgentLabel) -> Vec<String> {
        crate::inbox::pending(parent, author)
            .into_iter()
            .filter_map(|item| match item {
                WaitItem::Message { body, from, .. } if from.is_none() => Some(body),
                _ => None,
            })
            .collect()
    }

    /// The child's HEAD when it was declared is not an end: only a commit
    /// made after it is, and the agent is told which one.
    #[test]
    fn a_commit_after_the_mark_ends_it_and_one_before_never_does() {
        let (parent, author) = parent();
        let child = clank_repo();
        commit(child.path(), "before the declaration");
        let w = watched(parent.path(), &author, child.path(), Until::Commit);
        let round = round(parent.path(), &w, None).unwrap();
        assert!(!round.ended);
        assert!(told(parent.path(), &author).is_empty());
        let sha = commit(child.path(), "after the declaration");
        let round = super::round(parent.path(), &w, None).unwrap();
        assert!(round.ended);
        let said = told(parent.path(), &author);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].contains(&sha) && said[0].contains("after the declaration"),
            "{}",
            said[0]
        );
        assert!(
            said[0].contains("`team`") && said[0].contains("until commit"),
            "{}",
            said[0]
        );
        let message = crate::inbox::pending(parent.path(), &author).remove(0);
        let WaitItem::Message { from, repo, .. } = message else {
            panic!()
        };
        assert_eq!(from, None, "no agent sent it");
        assert_eq!(repo.as_deref(), Some(w.target.repo.as_str()));
    }

    /// `--until finished` ends at a plan's finish after the mark, never at
    /// a plain commit and never at a finish already in history.
    #[test]
    fn only_a_finish_after_the_mark_ends_a_finished_attendance() {
        let (parent, author) = parent();
        let child = clank_repo();
        let finish = |plan: &str| {
            std::fs::create_dir_all(child.path().join(".clank/plans")).unwrap();
            std::fs::write(
                child.path().join(format!(".clank/plans/{plan}.md")),
                "# p\n",
            )
            .unwrap();
            git(child.path(), &["add", "-A"]);
            git(
                child.path(),
                &["commit", "--quiet", "-m", &format!("[{plan}] intro")],
            );
            std::fs::create_dir_all(child.path().join(".clank/finished")).unwrap();
            std::fs::write(
                child.path().join(format!(".clank/finished/{plan}.md")),
                "# p\n",
            )
            .unwrap();
            git(
                child.path(),
                &["rm", "--quiet", &format!(".clank/plans/{plan}.md")],
            );
            git(child.path(), &["add", "-A"]);
            git(
                child.path(),
                &["commit", "--quiet", "-m", &format!("[{plan}] finish")],
            );
        };
        finish("old");
        let w = watched(parent.path(), &author, child.path(), Until::Finished);
        assert_eq!(w.target.mark.finished.len(), 1, "the old finish is marked");
        commit(child.path(), "unrelated");
        assert!(!round(parent.path(), &w, None).unwrap().ended);
        finish("new");
        assert!(round(parent.path(), &w, None).unwrap().ended);
        let said = told(parent.path(), &author);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("finished plan new"), "{}", said[0]);
    }

    /// A stall is told once while it stands and the attendance stands with
    /// it; a stall that clears and comes back is told again.
    #[test]
    fn a_stall_is_told_once_and_the_attendance_stands() {
        let (parent, author) = parent();
        let child = clank_repo();
        let mut w = watched(parent.path(), &author, child.path(), Until::Commit);
        crate::cli::block::asked(child.path(), "lead", "deploy", "may I deploy?");
        let first = round(parent.path(), &w, None).unwrap();
        assert!(!first.ended);
        assert_eq!(first.told, ["block/deploy".to_string()]);
        w.told = first.told;
        let again = round(parent.path(), &w, None).unwrap();
        assert_eq!(again.told, w.told);
        let said = told(parent.path(), &author);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].contains("block `deploy` waits for a person") && said[0].contains("stands"),
            "{}",
            said[0]
        );
        std::fs::remove_dir_all(child.path().join(".clank/blocks")).unwrap();
        w.told = round(parent.path(), &w, None).unwrap().told;
        assert!(w.told.is_empty(), "the episode is over");
        crate::cli::block::asked(child.path(), "lead", "deploy", "may I deploy now?");
        assert_eq!(
            round(parent.path(), &w, None).unwrap().told,
            ["block/deploy".to_string()]
        );
        assert_eq!(told(parent.path(), &author).len(), 2);
    }

    fn published(
        attending: Vec<crate::cli::agent_state::Attended>,
    ) -> crate::cli::agent_state::AgentState {
        use crate::cli::agent_state::*;
        AgentState {
            monitor: Observer {
                pid: 42,
                birth: None,
            },
            activity: Activity::Idle,
            since: 100,
            reachability: Reachability::Waiter {
                since: 100,
                build: None,
            },
            owed: None,
            nudge: Nudge::Nothing,
            cannot_resume: None,
            attending,
            asking: None,
            repeated: None,
        }
    }

    /// A child's agent whose check-in is due, as its current published
    /// state says, is a stall: the failure where a Grok child sat idle past
    /// its deadline. A stale state is not read for it: its monitor being
    /// gone is the stall.
    #[test]
    fn a_child_agent_past_its_deadline_is_a_stall() {
        use crate::cli::agent_state::View;
        let label = AgentLabel::parse("grok").unwrap();
        let state = published(vec![crate::cli::agent_state::Attended {
            task: "probe".into(),
            expect: None,
            desc: Some("the probe".into()),
            pid: None,
            token: None,
            at: "2026-12-16T00:00:00Z".into(),
            declared: true,
            check_in: Some(crate::cli::turn_custody::CHECK_IN_DUE.into()),
            unqualified: Some("past its deadline".into()),
            rests_on: None,
        }]);
        let seen = stalls_in(
            vec![(label.clone(), View::at(state.clone(), None, 200))],
            Vec::new(),
            200,
        );
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].key, "grok/due/probe/2026-12-16T00:00:00Z");
        assert!(
            seen[0].line.contains("past its deadline on \"the probe\""),
            "{}",
            seen[0].line
        );
        let fine = published(Vec::new());
        assert!(
            stalls_in(
                vec![(label.clone(), View::at(fine, None, 200))],
                Vec::new(),
                200
            )
            .is_empty()
        );
        let stale = stalls_in(
            vec![(label, View::at(state, Some("its monitor is gone"), 200))],
            Vec::new(),
            200,
        );
        assert_eq!(
            stale.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(),
            ["monitor"]
        );
    }

    /// A child that is gone, or whose watch was lost, ends the attendance
    /// with why: the agent is not left attending something nobody watches.
    #[test]
    fn a_child_that_cannot_be_watched_ends_it_with_why() {
        let (parent, author) = parent();
        let child = clank_repo();
        let w = watched(parent.path(), &author, child.path(), Until::Reply);
        let lost = round(parent.path(), &w, Some("the repo watcher stopped")).unwrap();
        assert!(lost.ended);
        drop(child);
        assert!(round(parent.path(), &w, None).unwrap().ended);
        let said = told(parent.path(), &author);
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].contains("the repo watcher stopped"), "{}", said[0]);
        assert!(
            said[1].contains("can no longer be watched: it is gone"),
            "{}",
            said[1]
        );
    }

    /// The mark holds what is already in the inbox from the child's agents,
    /// so only a reply sent after the declaration ends it.
    #[test]
    fn the_mark_holds_the_replies_already_waiting() {
        let (parent, author) = parent();
        let child = clank_repo();
        let from = crate::inbox::Sender {
            label: "lead".into(),
            repo: dunce::canonicalize(child.path()).unwrap(),
        };
        let early = crate::inbox::deliver(
            parent.path(),
            &author,
            Some(&from),
            "2026-12-16T00:00:00Z",
            "early",
        )
        .unwrap();
        let w = watched(parent.path(), &author, child.path(), Until::Reply);
        assert_eq!(w.target.mark.replies, [early]);
    }

    /// Watching reads the child and writes nothing there: its inbox, its
    /// agents' state and its blocks are as they were.
    #[test]
    fn a_look_writes_nothing_in_the_child() {
        let (parent, author) = parent();
        let child = clank_repo();
        let lead = AgentLabel::parse("lead").unwrap();
        crate::inbox::deliver(child.path(), &lead, None, "2026-12-16T00:00:00Z", "unacked")
            .unwrap();
        crate::cli::block::asked(child.path(), "lead", "q", "?");
        let snapshot = |dir: &Path| {
            let mut files = Vec::new();
            for sub in ["agents", "blocks"] {
                let mut stack = vec![dir.join(".clank").join(sub)];
                while let Some(d) = stack.pop() {
                    for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                        let p = e.path();
                        if p.is_dir() {
                            stack.push(p);
                        } else {
                            files.push((p.clone(), std::fs::read(&p).unwrap()));
                        }
                    }
                }
            }
            files.sort();
            files
        };
        let before = snapshot(child.path());
        let w = watched(parent.path(), &author, child.path(), Until::Commit);
        round(parent.path(), &w, None).unwrap();
        assert_eq!(snapshot(child.path()), before);
        assert_eq!(
            crate::inbox::pending(child.path(), &lead).len(),
            1,
            "still unacked"
        );
    }
}
