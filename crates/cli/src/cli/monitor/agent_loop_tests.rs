//! An agent's loop, through the monitor's own gathering and custody: what
//! a Stop is handed while LOOP.md exists, changes, and goes.

use super::fixtures::*;
use crate::cli::turn_custody::Turns;
use crate::cli::turn_wire::{Report, TurnResult};

const SESSION: &str = "session-looping";
const REVIEWER_SESSION: &str = "session-reviewing";

fn add_agent(
    repo: &std::path::Path,
    label: &str,
    session: &str,
    role: crate::cli::teams_config::RosterRole,
) -> AgentLabel {
    let author = AgentLabel::parse(label).unwrap();
    crate::cli::agent::add_repo_roster_agent(
        repo,
        &author,
        crate::cli::teams_config::AgentDescription {
            tool: clank_core::Tool::Claude,
            launch: None,
            initial_prompt: None,
        },
        role,
    )
    .unwrap();
    crate::agent_store::bind_session_to_agent(
        repo,
        &author,
        clank_core::Tool::Claude,
        &clank_core::SessionId::parse(session).unwrap(),
    )
    .unwrap();
    crate::agent_store::set_auto_mode(repo, &author, clank_core::AutoMode::On).unwrap();
    author
}

/// A repo whose master `claude` is bound to [`SESSION`] with auto on and
/// owes nothing.
async fn looping_repo() -> (TempRepo, AgentLabel) {
    let repo = TempRepo::new();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .unwrap();
    assert!(init.success());
    let author = add_agent(
        repo.path(),
        "claude",
        SESSION,
        crate::cli::teams_config::RosterRole::Commit,
    );
    crate::cli::agent::set_repo_master(repo.path(), &author).unwrap();
    (repo, author)
}

/// A plan queued, which an idle master is owed as a promotion.
fn queue_a_plan(repo: &std::path::Path) {
    let queue = repo.join(".clank/queue");
    std::fs::create_dir_all(&queue).unwrap();
    std::fs::write(queue.join("500-next.md"), "# next\nDo the next thing.\n").unwrap();
}

/// [`looping_repo`] with a commit reviewer `rev` bound to
/// [`REVIEWER_SESSION`] with auto on, and plan `foo` introduced, which
/// `rev` owes a review.
async fn reviewing_repo() -> (TempRepo, AgentLabel) {
    let (repo, _) = looping_repo().await;
    let rev = add_agent(
        repo.path(),
        "rev",
        REVIEWER_SESSION,
        crate::cli::teams_config::RosterRole::Commit,
    );
    std::fs::write(
        repo.path().join(".clank/.gitignore"),
        "/cache/\n/agents/\n/shelved/\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.path().join(".clank/plans")).unwrap();
    std::fs::write(repo.path().join(".clank/plans/foo.md"), "# foo\n\nbody\n").unwrap();
    for args in [
        vec!["add", "-A"],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "-m",
            "[foo] intro",
        ],
    ] {
        let status = std::process::Command::new("git")
            .args(&args)
            .current_dir(repo.path())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    (repo, rev)
}

fn session_of(author: &AgentLabel) -> &'static str {
    match author.as_str() {
        "rev" => REVIEWER_SESSION,
        _ => SESSION,
    }
}

fn stop_report(author: &AgentLabel) -> Report {
    Report::TurnEnd {
        stop: clank_core::turn_policy::TurnEndReport {
            tasks: clank_core::turn_policy::TaskSnapshot::Unavailable,
            hook_started: None,
            tool: clank_core::Tool::Claude,
            session: clank_core::SessionId::parse(session_of(author)).unwrap(),
            place: Default::default(),
            capped: false,
        },
        deadline: u64::MAX,
        questions: Vec::new(),
    }
}

/// One Stop of `author`'s as the monitor answers it from `repo` now, and
/// what it gathered to answer it.
async fn stop_once(
    repo: &std::path::Path,
    author: &AgentLabel,
    turns: &mut Turns,
    conn: u64,
) -> (
    crate::cli::turn_wire::Frame,
    crate::cli::turn_custody::Gathered,
) {
    let state = folded(repo).await.unwrap();
    let g = Sources::hosting(Default::default()).gather(
        repo,
        Some(&state),
        author,
        &mut Reading::afresh(),
    );
    let frame = turns
        .answer(author, conn, &stop_report(author), true, &g)
        .unwrap();
    (frame, g)
}

/// One Stop of `author`'s as the monitor answers it from `repo` now,
/// delivered: the text it was handed.
async fn yield_once(
    repo: &std::path::Path,
    author: &AgentLabel,
    turns: &mut Turns,
    conn: u64,
) -> String {
    let (frame, g) = stop_once(repo, author, turns, conn).await;
    let presentation = frame.presentation().expect("handed work").clone();
    turns
        .result(author, conn, TurnResult::Delivered { presentation }, &g)
        .unwrap();
    frame.rendered.unwrap_or_default()
}

/// With nothing else owed, each Stop is handed LOOP.md's current text
/// under the agent's own role, an edit changes the next one, running past
/// the repeat threshold never escalates, and once it ends nothing is owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_loop_is_delivered_while_the_role_owes_nothing() {
    let (repo, author) = looping_repo().await;
    let mut turns = Turns::new(repo.path().to_path_buf());
    crate::cli::agent_loop::set(repo.path(), &author, "watch CI\nend when green", false).unwrap();
    let looped = yield_once(repo.path(), &author, &mut turns, 1).await;
    assert!(
        looped.starts_with("Clank: work for `claude` (master)"),
        "{looped}"
    );
    assert!(looped.contains("watch CI"), "{looped}");
    assert!(looped.contains("end when green"), "{looped}");

    crate::cli::agent_loop::set(repo.path(), &author, "watch deploys", true).unwrap();
    for conn in 2..2 + 2 * clank_core::turn_policy::ESCALATE_AT as u64 {
        let text = yield_once(repo.path(), &author, &mut turns, conn).await;
        assert!(text.contains("watch deploys"), "{text}");
        assert!(!text.contains("watch CI"), "{text}");
        assert!(!text.contains("times unchanged"), "{text}");
    }

    crate::cli::agent_loop::end(repo.path(), &author, "deploys are green", 7).unwrap();
    let (ended, _) = stop_once(repo.path(), &author, &mut turns, 100).await;
    assert_eq!(ended.verdict, crate::cli::turn_wire::WireVerdict::Park);
}

/// A master running a loop is still handed a queued plan to promote, and
/// the loop waits behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_master_with_a_loop_is_still_handed_promotions() {
    let (repo, author) = looping_repo().await;
    crate::cli::agent_loop::set(repo.path(), &author, "watch CI", false).unwrap();
    queue_a_plan(repo.path());
    let mut turns = Turns::new(repo.path().to_path_buf());
    let text = yield_once(repo.path(), &author, &mut turns, 1).await;
    assert!(text.contains("promote: next"), "{text}");
    assert!(!text.contains("watch CI"), "{text}");
}

/// A reviewer running a loop is woken for the review it owes, which is
/// what the gate waits on; the loop waits behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reviewer_with_a_loop_is_woken_for_its_review() {
    let (repo, rev) = reviewing_repo().await;
    crate::cli::agent_loop::set(repo.path(), &rev, "watch CI", false).unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let text = yield_once(repo.path(), &rev, &mut turns, 1).await;
    assert!(
        text.starts_with("Clank: work for `rev` (reviewer)"),
        "{text}"
    );
    assert!(text.contains("reviewer: review foo"), "{text}");
    assert!(!text.contains("watch CI"), "{text}");
}

/// Attendance holds a loop but not the role's work: a reviewer attending
/// is handed the review it has not yet been shown, and once shown, its
/// next Stop parks with the review quieted and the loop held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attendance_holds_the_loop_but_not_the_roles_work() {
    let (repo, rev) = reviewing_repo().await;
    crate::cli::agent_loop::set(repo.path(), &rev, "watch CI", false).unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let state = folded(repo.path()).await.unwrap();
    let attend = crate::cli::monitor::Control::Attend {
        author: rev.to_string(),
        session: clank_core::SessionId::parse(REVIEWER_SESSION).unwrap(),
        name: "bj0onbq1u".into(),
        desc: None,
        expect_ms: 60 * 60 * 1000,
    };
    super::custody::turn_control(repo.path(), &mut turns, &attend, |who| {
        Sources::hosting(Default::default()).gather(
            repo.path(),
            Some(&state),
            who,
            &mut Reading::afresh(),
        )
    })
    .map_err(|n| format!("{n:?}"))
    .unwrap();

    let text = yield_once(repo.path(), &rev, &mut turns, 1).await;
    assert!(text.contains("reviewer: review foo"), "{text}");
    assert!(!text.contains("watch CI"), "{text}");
    let (again, _) = stop_once(repo.path(), &rev, &mut turns, 2).await;
    assert_eq!(again.verdict, crate::cli::turn_wire::WireVerdict::Park);
}

/// A message waiting for a loop agent is handed over alone; the loop
/// waits behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_is_delivered_before_the_loop() {
    let (repo, author) = looping_repo().await;
    crate::cli::agent_loop::set(repo.path(), &author, "watch CI", false).unwrap();
    crate::inbox::deliver(repo.path(), &author, None, "now", "Rebase please").unwrap();
    let mut turns = Turns::new(repo.path().to_path_buf());
    let text = yield_once(repo.path(), &author, &mut turns, 1).await;
    assert!(text.contains("Rebase please"), "{text}");
    assert!(!text.contains("watch CI"), "{text}");
}

/// `author`'s fold in `repo` as a wait folds it: declared when the wait is
/// on the agent's own events or deadline, otherwise as the carrier's.
async fn owed(repo: &std::path::Path, author: &AgentLabel, declared: bool) -> Vec<WaitItem> {
    let state = folded(repo).await.unwrap();
    let reviews = crate::fs_plan_state_lookup::FsPlanStateLookup::new(repo, state.head.as_ref());
    let inputs = crate::cli::wait::derive_wait_inputs(repo, author).unwrap();
    let inputs = if declared { inputs.declared() } else { inputs };
    let status = state
        .fold
        .derive_status(&reviews, &inputs.work_policy, None);
    crate::cli::wait::owed_for(
        repo,
        author,
        &inputs,
        &status,
        &state.fold,
        &mut Vec::new(),
        &crate::cli::github::log::Sidecars::never_waiting(),
    )
}

/// A wait on the agent's own events or deadline is declared waiting: with
/// nothing else owed its fold hands over nothing, while the carrier's fold
/// hands over the loop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declared_wait_holds_the_loop_and_the_carrier_hands_it_over() {
    let (repo, author) = looping_repo().await;
    crate::cli::agent_loop::set(repo.path(), &author, "watch CI", false).unwrap();
    assert_eq!(owed(repo.path(), &author, true).await, Vec::new());
    assert_eq!(
        owed(repo.path(), &author, false).await,
        vec![WaitItem::Loop {
            instruction: "watch CI".into()
        }]
    );
}

/// A declared wait of a reviewer running a loop returns the review it
/// owes, and so does the carrier's fold, neither with the loop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declared_wait_returns_the_roles_work_beneath_a_loop() {
    let (repo, rev) = reviewing_repo().await;
    crate::cli::agent_loop::set(repo.path(), &rev, "watch CI", false).unwrap();
    for declared in [true, false] {
        let items = owed(repo.path(), &rev, declared).await;
        assert!(
            matches!(items.as_slice(), [WaitItem::Reviewer { plan, .. }] if plan.as_str() == "foo"),
            "declared {declared}: {items:?}"
        );
    }
}

type Declared = (std::path::PathBuf, crate::cli::monitor::Control);

/// What a wait declares, and to which repo's monitor, handed to the test
/// as the monitor would take it; and what to do once an observer is
/// observing.
struct Forwarding {
    to: tokio::sync::mpsc::UnboundedSender<Declared>,
    home: Option<(std::path::PathBuf, AgentLabel)>,
    observing: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Forwarding {
    fn to(to: tokio::sync::mpsc::UnboundedSender<Declared>) -> Self {
        Forwarding {
            to,
            home: None,
            observing: std::sync::Mutex::new(None),
        }
    }
}

impl crate::cli::wait::Announce for Forwarding {
    fn submit<'a>(
        &'a self,
        repo: &'a std::path::Path,
        control: crate::cli::monitor::Control,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<String, crate::cli::attend::NotDone>>
                + Send
                + 'a,
        >,
    > {
        let sent = self.to.send((repo.to_path_buf(), control)).is_ok();
        Box::pin(async move {
            match sent {
                true => Ok("recorded".into()),
                false => Err(crate::cli::attend::NotDone::NotTaken("gone".into())),
            }
        })
    }

    fn home(&self) -> Option<(std::path::PathBuf, AgentLabel)> {
        self.home.clone()
    }

    fn observing(&self) {
        if let Some(then) = self.observing.lock().unwrap().take() {
            then();
        }
    }
}

/// `repo`'s monitor taking one control declared for `author`, which must
/// have been sent to that repo.
async fn take(
    repo: &std::path::Path,
    author: &AgentLabel,
    turns: &mut Turns,
    controls: &mut tokio::sync::mpsc::UnboundedReceiver<Declared>,
) -> crate::cli::monitor::Control {
    let (to, control) = tokio::time::timeout(std::time::Duration::from_secs(30), controls.recv())
        .await
        .expect("the wait declared in time")
        .expect("the wait declared before it ended");
    assert_eq!(
        to.canonicalize().unwrap(),
        repo.canonicalize().unwrap(),
        "declared to the wrong repo: {control:?}"
    );
    let state = folded(repo).await.unwrap();
    super::custody::turn_control(repo, turns, &control, |who| {
        Sources::hosting(Default::default()).gather(repo, Some(&state), who, &mut Reading::afresh())
    })
    .map_err(|n| format!("{n:?}"))
    .unwrap();
    assert!(turns.state(author).is_some());
    control
}

/// A wait the agent runs on its own events is declared waiting for its
/// session: a Stop while it runs parks with the loop held, and once the
/// wait returns and takes its declaration back, the next yield fires the
/// loop again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_explicit_wait_holds_the_loop_at_a_concurrent_stop_until_it_ends() {
    use crate::cli::monitor::Control;
    let (repo, author) = looping_repo().await;
    crate::cli::agent_loop::set(repo.path(), &author, "watch CI", false).unwrap();
    let (tx, mut controls) = tokio::sync::mpsc::unbounded_channel();
    let args = crate::cli::WaitArgs {
        repo: Some(repo.path().to_path_buf()),
        author: Some(author.to_string()),
        die_with_owner: false,
        deliver_to_session: None,
        turn_end: false,
        automatic: false,
        json: true,
        events: vec![
            serde_json::json!({"kind": "timer", "name": "far", "due_at": "2999-01-01T00:00:00Z",
                "content": "never"})
            .to_string(),
        ],
        r#for: None,
        peek: false,
        no_cache: false,
    };
    let wait =
        tokio::spawn(
            async move { crate::cli::wait::items_announcing(args, &Forwarding::to(tx)).await },
        );
    let mut turns = Turns::new(repo.path().to_path_buf());
    let declared = take(repo.path(), &author, &mut turns, &mut controls).await;
    assert!(matches!(declared, Control::Run { .. }), "{declared:?}");

    let state = folded(repo.path()).await.unwrap();
    let g = Sources::hosting(Default::default()).gather(
        repo.path(),
        Some(&state),
        &author,
        &mut Reading::afresh(),
    );
    let held = turns
        .answer(&author, 1, &stop_report(&author), true, &g)
        .unwrap();
    assert_eq!(
        held.verdict,
        crate::cli::turn_wire::WireVerdict::Park,
        "the wait holds the loop"
    );

    crate::inbox::deliver(repo.path(), &author, None, "now", "Rebase please").unwrap();
    let withdrawn = take(repo.path(), &author, &mut turns, &mut controls).await;
    assert!(matches!(withdrawn, Control::Clear { .. }), "{withdrawn:?}");
    let woke = wait.await.unwrap().unwrap().unwrap();
    let [WaitItem::Message { presentation, .. }] = woke.as_slice() else {
        panic!("the wait returned on the message: {woke:?}");
    };
    let seq = presentation.as_ref().expect("logged").seq;
    let events = crate::agent_store::agents_root(repo.path()).join("claude/events");
    let mut log =
        crate::cli::github::log::EventLog::open(&events, crate::inbox::MESSAGES_SOURCE).unwrap();
    log.load();
    log.append_ack(seq).unwrap();
    drop(log);

    let looped = yield_once(repo.path(), &author, &mut turns, 2).await;
    assert!(looped.contains("watch CI"), "{looped}");
}

/// A repo with one commit, which nothing is bound in.
fn observed_repo() -> TempRepo {
    let repo = TempRepo::new();
    commit_in(repo.path(), "first");
    repo
}

fn commit_in(repo: &std::path::Path, message: &str) {
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            message,
        ],
    ] {
        let status = std::process::Command::new("git")
            .args(&args)
            .current_dir(repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
}

/// A caller bound only in repo A observing repo B declares its waiting in
/// A: a Stop in A parks with the loop held, B is given no agent or
/// binding, and the observer's end, on a commit made in B only once it
/// has its baseline and watch, takes that same declaration back in A, so
/// the next yield there fires the loop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_observer_of_another_repo_holds_the_loop_in_its_own() {
    use crate::cli::monitor::Control;
    let (home, author) = looping_repo().await;
    crate::cli::agent_loop::set(home.path(), &author, "watch CI", false).unwrap();
    let observed = observed_repo();
    let (tx, mut controls) = tokio::sync::mpsc::unbounded_channel();
    let args = crate::cli::WaitArgs {
        repo: Some(observed.path().to_path_buf()),
        author: None,
        die_with_owner: false,
        deliver_to_session: None,
        turn_end: false,
        automatic: false,
        json: true,
        events: Vec::new(),
        r#for: Some(crate::cli::WaitFor::Commit),
        peek: false,
        no_cache: false,
    };
    let second = observed.path().to_path_buf();
    let announcing = Forwarding {
        home: Some((home.path().to_path_buf(), author.clone())),
        observing: std::sync::Mutex::new(Some(Box::new(move || commit_in(&second, "second")))),
        ..Forwarding::to(tx)
    };
    let wait =
        tokio::spawn(async move { crate::cli::wait::items_announcing(args, &announcing).await });
    let mut turns = Turns::new(home.path().to_path_buf());
    let declared = take(home.path(), &author, &mut turns, &mut controls).await;
    let Control::Run { proof, .. } = &declared else {
        panic!("{declared:?}");
    };
    let proof = proof.clone();

    let state = folded(home.path()).await.unwrap();
    let g = Sources::hosting(Default::default()).gather(
        home.path(),
        Some(&state),
        &author,
        &mut Reading::afresh(),
    );
    let held = turns
        .answer(&author, 1, &stop_report(&author), true, &g)
        .unwrap();
    assert_eq!(held.verdict, crate::cli::turn_wire::WireVerdict::Park);

    let withdrawn = take(home.path(), &author, &mut turns, &mut controls).await;
    assert!(
        matches!(&withdrawn, Control::Clear {
            which: clank_core::turn_policy::Clearing::Run(p), ..
        } if *p == proof),
        "{withdrawn:?}"
    );
    assert!(wait.await.unwrap().unwrap().is_none());
    assert!(
        !crate::agent_store::agents_root(observed.path())
            .join(author.as_str())
            .exists(),
        "nothing of the caller's is made in the observed repo"
    );

    let looped = yield_once(home.path(), &author, &mut turns, 2).await;
    assert!(looped.contains("watch CI"), "{looped}");
}
