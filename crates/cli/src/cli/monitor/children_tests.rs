//! Attended children through the monitor: its watch on each child, the
//! loop recording what each told, and the parent's one wait.

use super::*;
use crate::cli::attend_child::Observed;
use crate::cli::attend_child::tests::{clank_repo, commit};
use crate::cli::monitor::fixtures::*;
use crate::cli::teams_config::{AgentDescription, RosterRole};
use clank_core::turn_policy::{AttendRequest, ChildTarget, Until, WatchId};
use clank_core::{AutoMode, SessionId, Tool};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// A Grok master bound in a repo of its own: the parent.
fn parent() -> (tempfile::TempDir, AgentLabel, SessionId) {
    let temp = tempfile::tempdir().unwrap();
    crate::cli::config::without_user_layer::for_repo(temp.path());
    let author = AgentLabel::parse("grok").unwrap();
    crate::cli::agent::add_repo_roster_agent(
        temp.path(),
        &author,
        AgentDescription {
            tool: Tool::Grok,
            launch: None,
            initial_prompt: None,
        },
        RosterRole::Master,
    )
    .unwrap();
    crate::agent_store::set_auto_mode(temp.path(), &author, AutoMode::On).unwrap();
    let session = SessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
    crate::agent_store::bind_session_to_agent(temp.path(), &author, Tool::Grok, &session).unwrap();
    (temp, author, session)
}

/// The automatic Grok wait of `session`, connected.
async fn connecting(
    repo: &std::path::Path,
    author: &AgentLabel,
    session: &SessionId,
) -> (Client, tokio::io::BufReader<tokio::net::UnixStream>) {
    let (server, mut peer) = tokio::net::UnixStream::pair().unwrap();
    let hello = Hello {
        proto: PROTO,
        build: None,
        repo: repo.to_string_lossy().into(),
        who: Who::Agent {
            author: author.to_string(),
            holder: Some(Holder {
                tool: Tool::Grok,
                session: session.to_string(),
            }),
            has_cli_sources: false,
            turn_end: None,
            automatic: true,
        },
    };
    peer.write_all(format!("{}\n", serde_json::to_string(&hello).unwrap()).as_bytes())
        .await
        .unwrap();
    let client = admit(server, repo).await.unwrap().client();
    let mut peer = tokio::io::BufReader::new(peer);
    let mut welcome = String::new();
    peer.read_line(&mut welcome).await.unwrap();
    (client, peer)
}

/// `author`'s attendance on `child` until `until`, declared now under
/// `name` (the child's path by default): its child and its watch.
fn attend(
    custody: &mut Custody,
    repo: &std::path::Path,
    author: &AgentLabel,
    session: &SessionId,
    child: &std::path::Path,
    until: Until,
    name: Option<&str>,
) -> (String, WatchId) {
    let child = dunce::canonicalize(child).unwrap();
    let target = ChildTarget {
        repo: child.display().to_string(),
        until,
        mark: crate::cli::attend_child::mark(repo, author, &child).unwrap(),
    };
    let g = crate::cli::turn_custody::Gathered::of(repo, author, Some((&[], None)));
    let name = name.map_or_else(|| target.repo.clone(), str::to_string);
    let repo_s = target.repo.clone();
    custody
        .turns
        .attend(
            author,
            AttendRequest::Child {
                session: session.clone(),
                name: name.clone(),
                desc: None,
                expect: 3_600_000,
                target,
            },
            &g,
        )
        .unwrap();
    let watch = custody
        .turns
        .children()
        .into_iter()
        .filter(|w| w.name == name && w.target.repo == repo_s)
        .map(|w| w.watch)
        .max()
        .unwrap();
    (repo_s, watch)
}

fn custody_of(repo: &std::path::Path) -> Custody {
    Custody::of(
        crate::cli::turn_custody::Turns::new(repo.to_path_buf()),
        crate::cli::recovery::Driver::new(Default::default(), Default::default()),
    )
}

/// Act on `heard` as the loop does, as `owner`.
fn act(custody: &mut Custody, repo: &std::path::Path, heard: ChildNews, owner: bool) {
    let mut clients = vec![];
    let mut sources = Sources::hosting(Default::default());
    let _ = in_clients(&mut clients, |clients| {
        child_heard(repo, heard, owner, None, clients, &mut sources, custody)
    });
}

/// Act as owner on what the watches report until `done` holds.
async fn settle(custody: &mut Custody, repo: &std::path::Path, done: impl Fn(&Custody) -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !done(custody) {
            let heard = custody.children_saw.recv().await.unwrap();
            act(custody, repo, heard, true);
        }
    })
    .await
    .expect("settled");
}

/// The next write's report, left unacted on.
async fn next_written(custody: &mut Custody) -> ChildNews {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let heard = custody.children_saw.recv().await.unwrap();
            if matches!(heard, ChildNews::Written { .. }) {
                return heard;
            }
        }
    })
    .await
    .expect("the write reports")
}

fn standing(custody: &Custody) -> Vec<(String, WatchId)> {
    custody
        .turns
        .children()
        .into_iter()
        .map(|w| (w.name, w.watch))
        .collect()
}

/// clank's own messages to `author`: what it was told.
fn told(repo: &std::path::Path, author: &AgentLabel) -> Vec<String> {
    crate::inbox::pending(repo, author)
        .into_iter()
        .filter_map(|item| match item {
            WaitItem::Message { body, from, .. } if from.is_none() => Some(body),
            _ => None,
        })
        .collect()
}

fn ended() -> Observed {
    Observed {
        end: Some(WaitItem::ForCommit {
            sha: clank_core::ids::CommitSha::parse("abc1234").unwrap(),
            subject: "done".into(),
        }),
        stalls: Vec::new(),
        gone: None,
        next_due: None,
    }
}

fn key(author: &AgentLabel, session: &SessionId, watch: WatchId) -> WatchKey {
    WatchKey {
        author: author.clone(),
        session: session.clone(),
        watch,
    }
}

/// Three children attended through one Grok parent's automatic wait. A
/// commit in the first ends its attendance with a message; the third's
/// block is told once while its attendance stands; a reply from the
/// second's agent ends that one by itself. The monitor watches each child
/// only while it is attended, and the parent's one wait is handed all
/// three at once.
#[tokio::test(flavor = "multi_thread")]
async fn several_children_wake_the_parents_one_wait() {
    let (repo, author, session) = parent();
    let (a, b, c) = (clank_repo(), clank_repo(), clank_repo());
    commit(a.path(), "before the declaration");
    crate::cli::block::asked(c.path(), "lead", "deploy", "may I deploy?");
    let mut custody = custody_of(repo.path());
    let (a_repo, _) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        a.path(),
        Until::Commit,
        None,
    );
    let (b_repo, _) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        b.path(),
        Until::Reply,
        None,
    );
    let (c_repo, _) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        c.path(),
        Until::Finished,
        None,
    );

    custody.track_children(true);
    assert_eq!(custody.watching_children(), 3);
    let blocked = |c: &Custody| c.turns.children().iter().any(|w| !w.told.is_empty());
    settle(&mut custody, repo.path(), blocked).await;
    assert_eq!(
        told(repo.path(), &author).len(),
        1,
        "only the block is news at the first look"
    );
    assert_eq!(
        standing(&custody).len(),
        3,
        "the commit before the declaration ends nothing"
    );
    let sha = commit(a.path(), "after the declaration");
    settle(&mut custody, repo.path(), |c| c.turns.children().len() == 2).await;
    let names: Vec<String> = standing(&custody).into_iter().map(|s| s.0).collect();
    assert_eq!(
        names,
        [b_repo.clone(), c_repo.clone()],
        "the commit ended A's"
    );
    custody.track_children(true);
    assert_eq!(
        custody.watching_children(),
        2,
        "the ended child is no longer watched"
    );
    let _ = a_repo;

    let lead = crate::inbox::Sender {
        label: "lead".into(),
        repo: std::path::PathBuf::from(&b_repo),
    };
    crate::inbox::deliver(
        repo.path(),
        &author,
        Some(&lead),
        "2026-12-16T00:00:00Z",
        "B is done",
    )
    .unwrap();

    let (wait, mut peer) = connecting(repo.path(), &author, &session).await;
    let mut clients = vec![wait];
    let state = folded(repo.path()).await.unwrap();
    let _ = present_to(
        repo.path(),
        &mut clients,
        &state,
        None,
        &mut Sources::hosting(Default::default()),
        &mut Reading::afresh(),
        Some(&mut custody),
    );
    let items = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let mut line = String::new();
            assert!(
                peer.read_line(&mut line).await.unwrap() > 0,
                "the wait closed"
            );
            if let Note::Presented { items, .. } = serde_json::from_str::<Note>(&line).unwrap() {
                return items;
            }
        }
    })
    .await
    .expect("the one wait is woken");
    let bodies: Vec<String> = items
        .iter()
        .filter_map(|p| match &p.item {
            WaitItem::Message { body, .. } => Some(body.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(bodies.len(), 3, "{bodies:?}");
    assert!(
        bodies
            .iter()
            .any(|b| b.contains("block `deploy` waits for a person")),
        "{bodies:?}"
    );
    assert!(bodies.iter().any(|b| b.contains(&sha)), "{bodies:?}");
    assert!(bodies.iter().any(|b| b == "B is done"), "{bodies:?}");
    let names: Vec<String> = standing(&custody).into_iter().map(|s| s.0).collect();
    assert_eq!(names, [c_repo], "the reply ended B's; C's stands");
}

/// Two children attended under one name are two attendances: both are
/// watched, and each ends on its own child's commit.
#[tokio::test(flavor = "multi_thread")]
async fn two_children_sharing_a_name_are_each_watched_and_end_alone() {
    let (repo, author, session) = parent();
    let (a, b) = (clank_repo(), clank_repo());
    let mut custody = custody_of(repo.path());
    let (_, wa) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        a.path(),
        Until::Commit,
        Some("team"),
    );
    let (_, wb) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        b.path(),
        Until::Commit,
        Some("team"),
    );
    assert_ne!(wa, wb);
    custody.track_children(true);
    assert_eq!(custody.watching_children(), 2, "both are watched");
    commit(a.path(), "a moves");
    settle(&mut custody, repo.path(), |c| c.turns.children().len() == 1).await;
    assert_eq!(standing(&custody), [("team".to_string(), wb)], "b's stands");
    commit(b.path(), "b moves");
    settle(&mut custody, repo.path(), |c| c.turns.children().is_empty()).await;
    assert_eq!(told(repo.path(), &author).len(), 2);
}

/// A look made for the attendance before its end changed tells nothing
/// and ends nothing, and neither does a write recorded for it.
#[tokio::test]
async fn a_look_for_the_old_end_neither_tells_nor_ends_the_renewed_one() {
    let (repo, author, session) = parent();
    let child = clank_repo();
    let mut custody = custody_of(repo.path());
    let (_, old) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Commit,
        None,
    );
    let (_, new) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Finished,
        None,
    );
    assert_ne!(old, new);
    act(
        &mut custody,
        repo.path(),
        ChildNews::Saw {
            key: key(&author, &session, old),
            observed: Box::new(ended()),
        },
        true,
    );
    assert_eq!(custody.writes_in_flight(), 0, "nothing is written for it");
    act(
        &mut custody,
        repo.path(),
        ChildNews::Written {
            key: key(&author, &session, old),
            told: Vec::new(),
            ended: true,
            written: Ok(true),
        },
        true,
    );
    assert_eq!(standing(&custody).len(), 1, "the renewed attendance stands");
    assert!(told(repo.path(), &author).is_empty());
}

/// How a held write's authority is taken away while it waits.
#[derive(Debug, Clone, Copy)]
enum Revoked {
    /// `clank attend --clear`, then the same child attended again.
    Cleared,
    /// The same child attended again until something else.
    NewEnd,
    /// Another session took the label, and attended the same child.
    Rebound,
    /// The monitor stopped owning the repo.
    Disowned,
}

/// `request` as the monitor's control path carries it out.
fn request(custody: &mut Custody, repo: &std::path::Path, request: Control) {
    let mut sources = Sources::hosting(Default::default());
    custody
        .turn_request(repo, &request, None, &mut sources)
        .unwrap_or_else(|note| panic!("{note:?}"));
}

/// A write authorized for an attendance, held behind the agent's message
/// lock while its authority is taken away, appends nothing once the lock
/// is released, and what replaced the attendance stands.
/// The lock a write is held behind.
#[derive(Debug, Clone, Copy)]
enum Behind {
    /// The agent's message writer lock, which it waits for first.
    Writer,
    /// The message log's sidecar, which it waits for holding the writer
    /// lock and its permit: its last wait before it asks its authority.
    Sidecar,
}

/// The lock `behind` names, held elsewhere until dropped.
enum Holding {
    Writer(#[allow(dead_code)] std::fs::File),
    Sidecar(crate::cli::github::log::tests::Held),
}

async fn a_held_write_whose_authority_is_revoked_appends_nothing(how: Revoked, behind: Behind) {
    let (repo, author, session) = parent();
    let child = clank_repo();
    let mut custody = custody_of(repo.path());
    let (name, watch) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Commit,
        None,
    );
    custody.track_children(true);
    // Marked before any lock is held: marking reads the inbox.
    let mark =
        crate::cli::attend_child::mark(repo.path(), &author, std::path::Path::new(&name)).unwrap();
    let again = |until: Until, session: &SessionId| Control::AttendChild {
        author: author.to_string(),
        session: session.clone(),
        name: name.clone(),
        desc: None,
        expect_ms: 3_600_000,
        target: ChildTarget {
            repo: name.clone(),
            until,
            mark: mark.clone(),
        },
    };
    let events = crate::agent_store::agents_root(repo.path())
        .join(author.as_str())
        .join("events");
    let lock = match behind {
        Behind::Writer => Holding::Writer(crate::inbox::hold_writer(repo.path(), &author)),
        Behind::Sidecar => Holding::Sidecar(crate::cli::github::log::tests::hold(&[(
            &events, "messages",
        )])),
    };
    act(
        &mut custody,
        repo.path(),
        ChildNews::Saw {
            key: key(&author, &session, watch),
            observed: Box::new(ended()),
        },
        true,
    );
    assert_eq!(custody.writes_in_flight(), 1, "{how:?}: authorized");
    if let Holding::Sidecar(held) = &lock {
        let sidecar = held.paths()[0].clone();
        tokio::time::timeout(Duration::from_secs(10), async {
            while crate::cli::github::log::tests::blocked(&sidecar) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the write waits on the sidecar, holding the writer lock");
    }
    let next = SessionId::parse("22222222-2222-4222-8222-222222222222").unwrap();
    match how {
        Revoked::Cleared => {
            request(
                &mut custody,
                repo.path(),
                Control::Clear {
                    author: author.to_string(),
                    session: session.clone(),
                    which: clank_core::turn_policy::Clearing::Named(name.clone()),
                },
            );
            request(&mut custody, repo.path(), again(Until::Commit, &session));
        }
        Revoked::NewEnd => request(&mut custody, repo.path(), again(Until::Finished, &session)),
        Revoked::Rebound => {
            crate::agent_store::bind_session_to_agent(repo.path(), &author, Tool::Grok, &next)
                .unwrap();
            request(&mut custody, repo.path(), again(Until::Commit, &next));
        }
        Revoked::Disowned => custody.track_children(false),
    }
    drop(lock);
    let written = next_written(&mut custody).await;
    assert!(
        matches!(
            &written,
            ChildNews::Written {
                written: Ok(false),
                ..
            }
        ),
        "{how:?} behind {behind:?}: abandoned at its authority check: {written:?}"
    );
    act(
        &mut custody,
        repo.path(),
        written,
        !matches!(how, Revoked::Disowned),
    );
    assert!(
        told(repo.path(), &author).is_empty(),
        "{how:?}: no event appended"
    );
    let standing = standing(&custody);
    assert_eq!(standing.len(), 1, "{how:?}: {standing:?}");
    let stands = custody.turns.children().remove(0);
    match how {
        Revoked::Disowned => assert_eq!(stands.watch, watch, "the attendance stands"),
        Revoked::Rebound => assert_eq!(stands.session, next, "the new session's stands"),
        Revoked::Cleared | Revoked::NewEnd => {
            assert_ne!(stands.watch, watch, "{how:?}: its replacement stands")
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_write_for_a_cleared_attendance_appends_nothing() {
    a_held_write_whose_authority_is_revoked_appends_nothing(Revoked::Cleared, Behind::Writer).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_write_for_a_cleared_attendance_behind_its_sidecar_appends_nothing() {
    a_held_write_whose_authority_is_revoked_appends_nothing(Revoked::Cleared, Behind::Sidecar)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_write_for_a_changed_end_appends_nothing() {
    a_held_write_whose_authority_is_revoked_appends_nothing(Revoked::NewEnd, Behind::Writer).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_write_for_a_changed_end_behind_its_sidecar_appends_nothing() {
    a_held_write_whose_authority_is_revoked_appends_nothing(Revoked::NewEnd, Behind::Sidecar).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_write_for_a_rebound_session_appends_nothing() {
    a_held_write_whose_authority_is_revoked_appends_nothing(Revoked::Rebound, Behind::Writer).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_write_for_a_rebound_session_behind_its_sidecar_appends_nothing() {
    a_held_write_whose_authority_is_revoked_appends_nothing(Revoked::Rebound, Behind::Sidecar)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_write_of_a_disowned_monitor_appends_nothing() {
    a_held_write_whose_authority_is_revoked_appends_nothing(Revoked::Disowned, Behind::Writer)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_write_of_a_disowned_monitor_behind_its_sidecar_appends_nothing() {
    a_held_write_whose_authority_is_revoked_appends_nothing(Revoked::Disowned, Behind::Sidecar)
        .await;
}

/// A revoked write is kept until it ends, never waited on, and a monitor
/// dropped with one in flight leaves it revoked.
#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_write_is_kept_until_it_ends() {
    let (repo, author, session) = parent();
    let child = clank_repo();
    let mut custody = custody_of(repo.path());
    let (_, watch) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Commit,
        None,
    );
    let lock = crate::inbox::hold_writer(repo.path(), &author);
    act(
        &mut custody,
        repo.path(),
        ChildNews::Saw {
            key: key(&author, &session, watch),
            observed: Box::new(ended()),
        },
        true,
    );
    custody.track_children(false);
    assert_eq!(custody.writes_in_flight(), 0);
    assert_eq!(custody.writes_revoked(), 1, "kept, not waited on");
    drop(lock);
    let _ = next_written(&mut custody).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            custody.track_children(false);
            if custody.writes_revoked() == 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("retired once it ended");
    assert!(told(repo.path(), &author).is_empty());
}

/// After a rebind, a look or a write for the old session's attendance does
/// nothing, and the new session's attendance on the same child stands.
#[tokio::test]
async fn a_rebound_sessions_looks_and_writes_do_nothing() {
    let (repo, author, session) = parent();
    let child = clank_repo();
    let mut custody = custody_of(repo.path());
    let (_, old) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Commit,
        None,
    );
    let next = SessionId::parse("22222222-2222-4222-8222-222222222222").unwrap();
    crate::agent_store::bind_session_to_agent(repo.path(), &author, Tool::Grok, &next).unwrap();
    let (_, new) = attend(
        &mut custody,
        repo.path(),
        &author,
        &next,
        child.path(),
        Until::Commit,
        None,
    );
    for heard in [
        ChildNews::Saw {
            key: key(&author, &session, old),
            observed: Box::new(ended()),
        },
        ChildNews::Saw {
            key: key(&author, &session, new),
            observed: Box::new(ended()),
        },
        ChildNews::Written {
            key: key(&author, &session, new),
            told: Vec::new(),
            ended: true,
            written: Ok(true),
        },
    ] {
        act(&mut custody, repo.path(), heard, true);
    }
    assert_eq!(custody.writes_in_flight(), 0);
    assert!(told(repo.path(), &author).is_empty());
    assert_eq!(
        standing(&custody).len(),
        1,
        "the new session's attendance stands"
    );
}

/// A monitor that does not own the repo watches no child, has nothing
/// written for a look, and records no write: only the owner tells anybody
/// anything.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_owner_watches_tells_and_records() {
    let (repo, author, session) = parent();
    let child = clank_repo();
    let mut custody = custody_of(repo.path());
    let (_, watch) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Commit,
        None,
    );
    custody.track_children(false);
    assert_eq!(custody.watching_children(), 0);
    custody.track_children(true);
    assert_eq!(custody.watching_children(), 1);
    custody.track_children(false);
    assert_eq!(custody.watching_children(), 0);
    act(
        &mut custody,
        repo.path(),
        ChildNews::Saw {
            key: key(&author, &session, watch),
            observed: Box::new(ended()),
        },
        false,
    );
    assert_eq!(custody.writes_in_flight(), 0);
    assert!(told(repo.path(), &author).is_empty());
    act(
        &mut custody,
        repo.path(),
        ChildNews::Saw {
            key: key(&author, &session, watch),
            observed: Box::new(ended()),
        },
        true,
    );
    let written = next_written(&mut custody).await;
    act(&mut custody, repo.path(), written, false);
    assert_eq!(
        standing(&custody).len(),
        1,
        "a write is not recorded by a monitor that lost the repo"
    );
}

/// One write per watch at a time: a look that comes while one is in
/// flight waits for it, and is judged against what it recorded, so a
/// stall is told once.
#[tokio::test(flavor = "multi_thread")]
async fn a_look_during_a_write_waits_and_tells_nothing_twice() {
    let (repo, author, session) = parent();
    let child = clank_repo();
    let mut custody = custody_of(repo.path());
    let (_, watch) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Commit,
        None,
    );
    let stalled = Observed {
        end: None,
        stalls: vec![clank_core::turn_policy::Stall {
            key: "block/q".into(),
            line: "block `q` waits".into(),
        }],
        gone: None,
        next_due: None,
    };
    for _ in 0..2 {
        act(
            &mut custody,
            repo.path(),
            ChildNews::Saw {
                key: key(&author, &session, watch),
                observed: Box::new(stalled.clone()),
            },
            true,
        );
    }
    assert_eq!(custody.writes_in_flight(), 1);
    let written = next_written(&mut custody).await;
    act(&mut custody, repo.path(), written, true);
    assert_eq!(
        custody.writes_in_flight(),
        0,
        "the held look found nothing new"
    );
    assert_eq!(told(repo.path(), &author).len(), 1);
    assert_eq!(custody.turns.children()[0].told, ["block/q".to_string()]);
}

/// A child whose Claude master `claude` is on its roster.
fn child_with_a_claude_master() -> (tempfile::TempDir, AgentLabel) {
    let child = clank_repo();
    let master = AgentLabel::parse("claude").unwrap();
    crate::cli::agent::add_repo_roster_agent(
        child.path(),
        &master,
        AgentDescription {
            tool: Tool::Claude,
            launch: None,
            initial_prompt: None,
        },
        RosterRole::Master,
    )
    .unwrap();
    (child, master)
}

/// The spawner's `--until reply` attendance is told, at its deadline and
/// once, that the child's master did not start and why: its session
/// landed in the repo itself, not the store clank set up. Nothing in the
/// child changes at the deadline, so only the watch's own wake there can
/// tell it; and no reply is invented, so the attendance stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_childs_failed_start_is_told_at_its_deadline_and_the_attendance_stands() {
    let (repo, author, session) = parent();
    let (child, master) = child_with_a_claude_master();
    let mut custody = custody_of(repo.path());
    let (child_repo, _) = attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Reply,
        None,
    );
    let (attempt, transcript) = crate::cli::start_check::tests::landed_in_the_repo(
        child.path(),
        &master,
        time::Duration::seconds(3),
    );
    let due = std::time::SystemTime::from(attempt.window().unwrap().1);
    custody.track_children(true);
    let told_any = |c: &Custody| c.turns.children().iter().any(|w| !w.told.is_empty());
    settle(&mut custody, repo.path(), told_any).await;
    assert!(
        std::time::SystemTime::now() >= due,
        "told before the start fell due"
    );
    let bodies = told(repo.path(), &author);
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(
        bodies[0].contains("`claude` did not start"),
        "{}",
        bodies[0]
    );
    assert!(
        bodies[0].contains(&transcript.display().to_string()),
        "{}",
        bodies[0]
    );
    let names: Vec<String> = standing(&custody).into_iter().map(|s| s.0).collect();
    assert_eq!(names, [child_repo], "a failed start is no reply");

    commit(child.path(), "something else happens");
    tokio::time::sleep(Duration::from_millis(500)).await;
    while let Ok(heard) = custody.children_saw.try_recv() {
        act(&mut custody, repo.path(), heard, true);
    }
    assert_eq!(told(repo.path(), &author).len(), 1, "told once");
}

/// The race at the deadline: a start whose own session checks in just
/// before it falls due is never told as failed, though the watch still
/// wakes there; a pending start is never told at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_checking_in_just_before_its_deadline_is_never_told() {
    let (repo, author, session) = parent();
    let (child, master) = child_with_a_claude_master();
    let mut custody = custody_of(repo.path());
    attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Reply,
        None,
    );
    let (attempt, _) = crate::cli::start_check::tests::landed_in_the_repo(
        child.path(),
        &master,
        time::Duration::seconds(2),
    );
    custody.track_children(true);
    let due = std::time::SystemTime::from(attempt.window().unwrap().1);
    let checked_in = async {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let sid = SessionId::parse("5b0f3d55-4a3e-4c55-9d1e-2f2f0f2d8a11").unwrap();
        crate::agent_store::bind_session_to_agent(child.path(), &master, Tool::Claude, &sid)
            .unwrap();
        assert!(
            crate::agent_store::start_checked_in(child.path(), &master, &attempt.id, &sid).unwrap()
        );
    };
    let watched = async {
        while std::time::SystemTime::now() < due + Duration::from_secs(1) {
            if let Ok(Some(heard)) =
                tokio::time::timeout(Duration::from_millis(100), custody.children_saw.recv()).await
            {
                act(&mut custody, repo.path(), heard, true);
            }
        }
    };
    tokio::join!(checked_in, watched);
    assert_eq!(told(repo.path(), &author), Vec::<String>::new());
}

/// A launch that fails in the child is told to the parent when its record
/// is written, not at the start's deadline: the watch hears the child's
/// state change, and the stall carries the error exec returned.
#[tokio::test(flavor = "multi_thread")]
async fn a_childs_failed_launch_is_told_when_it_is_recorded() {
    let (repo, author, session) = parent();
    let (child, master) = child_with_a_claude_master();
    let mut custody = custody_of(repo.path());
    attend(
        &mut custody,
        repo.path(),
        &author,
        &session,
        child.path(),
        Until::Reply,
        None,
    );
    let asked = crate::agent_store::request_start(
        child.path(),
        &master,
        Tool::Claude,
        time::OffsetDateTime::now_utc(),
    )
    .unwrap();
    custody.track_children(true);
    assert!(
        crate::agent_store::fail_start(child.path(), &master, &asked.id, "exec: no such file")
            .unwrap()
    );
    let told_any = |c: &Custody| c.turns.children().iter().any(|w| !w.told.is_empty());
    settle(&mut custody, repo.path(), told_any).await;
    assert!(
        time::OffsetDateTime::now_utc() < asked.window().unwrap().1,
        "told before the start's deadline"
    );
    let bodies = told(repo.path(), &author);
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(
        bodies[0].contains("`claude` did not start: its launch failed: exec: no such file"),
        "{}",
        bodies[0]
    );
}
