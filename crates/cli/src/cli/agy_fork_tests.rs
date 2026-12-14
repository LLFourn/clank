use std::sync::Mutex;

use super::*;
use crate::cli::fork::{ForkRequest, ForkSpec, save_fork_spec};
use crate::cli::fork_child::{Recovery, recover};

pub(crate) const SOURCE: &str = "910f96f5-e212-4518-a49b-b4ff81468fbf";
pub(crate) const CHILD: &str = "ce5d56bd-f15d-49ff-8959-4fd259325730";

const INITIALIZE_REPLY: &str = include_str!("../../tests/fixtures/agy/acp_initialize_reply.json");
const FORK_REPLY: &str = include_str!("../../tests/fixtures/agy/acp_session_fork_reply.json");
const MISSING_REPLY: &str =
    include_str!("../../tests/fixtures/agy/acp_session_fork_missing_reply.json");

fn recorded(reply: &str) -> Value {
    serde_json::from_str(reply).unwrap()
}

/// The recorded fork's `result`.
pub(crate) fn forked() -> Value {
    recorded(FORK_REPLY)["result"].clone()
}

type Answer = dyn Fn(&str) -> Result<Value, CallError> + Send + Sync;

pub(crate) struct Fake {
    pub calls: Mutex<Vec<(Backend, String)>>,
    answer: Box<Answer>,
}

impl Fake {
    pub(crate) fn new(
        answer: impl Fn(&str) -> Result<Value, CallError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            answer: Box::new(answer),
        }
    }

    /// agy as observed: the recorded reply.
    pub(crate) fn agy() -> Self {
        Self::new(|_| Ok(forked()))
    }

    fn forks(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait::async_trait(?Send)]
impl Acp for Fake {
    async fn fork(&self, backend: &Backend, source: &str) -> Result<Value, CallError> {
        self.calls
            .lock()
            .unwrap()
            .push((backend.clone(), source.to_string()));
        (self.answer)(source)
    }
}

fn no_calls() -> Fake {
    Fake::new(|source| panic!("no agy call expected, forked {source}"))
}

fn label() -> AgentLabel {
    AgentLabel::parse("tester").unwrap()
}

pub(crate) fn agy_spec() -> ForkSpec {
    ForkSpec {
        tool: Tool::Agy,
        from_session: Some(SOURCE.into()),
        prompt: "orient".into(),
        grok: None,
        fork_request: None,
    }
}

fn fork_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().canonicalize().unwrap();
    save_fork_spec(&repo, &label(), &agy_spec()).unwrap();
    (dir, repo)
}

fn backend(repo: &Path) -> Backend {
    Backend {
        program: "agy".into(),
        env: BTreeMap::new(),
        cwd: repo.to_path_buf(),
    }
}

async fn run(repo: &Path, acp: &dyn Acp) -> anyhow::Result<Session> {
    prepare(repo, &label(), &backend(repo), None, acp).await
}

fn intent(repo: &Path) -> Option<Option<String>> {
    load_fork_spec(repo, &label())
        .unwrap()
        .expect("intent kept")
        .fork_request
        .map(|i| i.child_id)
}

fn bound(repo: &Path) -> Option<String> {
    crate::agent_store::binding(repo, &label())
        .unwrap()
        .map(|s| s.id.as_str().to_string())
}

fn unknown(what: &str) -> CallError {
    CallError::Unknown(anyhow::anyhow!("{what}"))
}

#[tokio::test]
async fn a_fork_is_requested_on_the_record_and_its_child_bound() {
    let (_d, repo) = fork_repo();
    let at_call = std::sync::Arc::new(Mutex::new(None));
    let acp = Fake::new({
        let repo = repo.clone();
        let at_call = at_call.clone();
        move |_| {
            *at_call.lock().unwrap() = Some((intent(&repo), bound(&repo)));
            Ok(forked())
        }
    });
    let session = run(&repo, &acp).await.unwrap();
    assert_eq!(
        *at_call.lock().unwrap(),
        Some((Some(None), None)),
        "the request is recorded before it is sent, and nothing is bound"
    );
    assert_eq!((session.tool, session.id.as_str()), (Tool::Agy, CHILD));
    assert_eq!(
        *acp.calls.lock().unwrap(),
        [(backend(&repo), SOURCE.to_string())]
    );
    assert_eq!(bound(&repo).as_deref(), Some(CHILD));
    assert_eq!(
        intent(&repo),
        Some(Some(CHILD.into())),
        "the launch, not preparation, consumes the intent"
    );
}

#[tokio::test]
async fn a_lost_fork_reply_is_never_replayed() {
    let (_d, repo) = fork_repo();
    let acp = Fake::new(|_| Err(unknown("agy ACP preparation timed out")));
    let err = run(&repo, &acp).await.unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("clank fork recover tester"), "{msg}");
    assert!(msg.contains("agy conversations list"), "{msg}");
    assert_eq!(intent(&repo), Some(None));

    let err = run(&repo, &no_calls()).await.unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("may exist"), "{msg}");
    assert!(
        msg.contains("--child <id>") && msg.contains("--forget"),
        "{msg}"
    );
    assert_eq!(bound(&repo), None);
    assert_eq!(intent(&repo), Some(None));
}

#[tokio::test]
async fn a_fork_agy_refused_clears_the_request() {
    let (_d, repo) = fork_repo();
    let acp = Fake::new(|_| Err(CallError::Refused(anyhow::anyhow!("Session not found"))));
    let err = run(&repo, &acp).await.unwrap_err();
    assert!(format!("{err:#}").contains("Session not found"), "{err:#}");
    assert_eq!(intent(&repo), None);
    assert_eq!(bound(&repo), None);

    run(&repo, &Fake::agy()).await.unwrap();
    assert_eq!(bound(&repo).as_deref(), Some(CHILD), "the next start forks");
}

#[tokio::test]
async fn a_reply_naming_the_source_or_no_child_binds_nothing() {
    for reply in [json!({ "sessionId": SOURCE }), json!({ "models": {} })] {
        let (_d, repo) = fork_repo();
        let acp = Fake::new(move |_| Ok(reply.clone()));
        let err = run(&repo, &acp).await.unwrap_err();
        assert!(format!("{err:#}").contains("no child other than the source"));
        assert_eq!(intent(&repo), Some(None), "it may have forked");
        assert_eq!(bound(&repo), None);
    }
}

#[tokio::test]
async fn a_recorded_child_is_bound_without_forking_again() {
    let (_d, repo) = fork_repo();
    let mut spec = agy_spec();
    spec.fork_request = Some(ForkRequest {
        child_id: Some(CHILD.into()),
    });
    save_fork_spec(&repo, &label(), &spec).unwrap();
    assert_eq!(run(&repo, &no_calls()).await.unwrap().id.as_str(), CHILD);
    assert_eq!(bound(&repo).as_deref(), Some(CHILD));
}

#[tokio::test]
async fn a_recorded_child_that_is_the_source_is_refused() {
    let (_d, repo) = fork_repo();
    let mut spec = agy_spec();
    spec.fork_request = Some(ForkRequest {
        child_id: Some(SOURCE.into()),
    });
    save_fork_spec(&repo, &label(), &spec).unwrap();
    let err = run(&repo, &no_calls()).await.unwrap_err();
    assert!(format!("{err:#}").contains("is its source"), "{err:#}");
    assert_eq!(bound(&repo), None);
}

#[tokio::test]
async fn a_bound_child_resumes_with_no_call() {
    let (_d, repo) = fork_repo();
    run(&repo, &Fake::agy()).await.unwrap();
    assert_eq!(run(&repo, &no_calls()).await.unwrap().id.as_str(), CHILD);
}

/// An agy session bound since the intent was written (by `clank as`, say)
/// is the agent's: the start resumes it and asks agy for no child.
#[tokio::test]
async fn an_agent_bound_since_is_resumed_without_a_fork() {
    let (_d, repo) = fork_repo();
    let other = "11111111-2222-4333-8444-555555555555";
    crate::agent_store::bind_session_to_agent(
        &repo,
        &label(),
        Tool::Agy,
        &SessionId::parse(other).unwrap(),
    )
    .unwrap();
    assert_eq!(run(&repo, &no_calls()).await.unwrap().id.as_str(), other);
    assert_eq!(intent(&repo), None);
}

/// Two starts at once: the second waits on the state lock and finds the
/// child the first bound.
#[test]
fn concurrent_starts_fork_once_and_end_on_the_same_child() {
    let (_d, repo) = fork_repo();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(Some((entered_tx, release_rx)));
    let acp = Fake::new(move |_| {
        if let Some((entered, release)) = gate.lock().unwrap().take() {
            entered.send(()).unwrap();
            release.recv().unwrap();
        }
        Ok(forked())
    });
    let start = || {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(run(&repo, &acp))
    };
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(start);
        entered.recv().unwrap();
        let b = s.spawn(start);
        std::thread::sleep(std::time::Duration::from_millis(100));
        release.send(()).unwrap();
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(a.unwrap().id.as_str(), CHILD);
    assert_eq!(b.unwrap().id.as_str(), CHILD);
    assert_eq!(acp.forks(), 1);
}

async fn lost(repo: &Path) {
    run(repo, &Fake::new(|_| Err(unknown("connection reset"))))
        .await
        .unwrap_err();
}

#[tokio::test]
async fn an_adopted_child_is_bound_without_a_fork() {
    let (_d, repo) = fork_repo();
    lost(&repo).await;
    let said = recover(&repo, &label(), Recovery::Adopt(CHILD.into())).unwrap();
    assert!(said.contains("binds it and resumes it"), "{said}");
    assert_eq!(bound(&repo), None);
    assert_eq!(intent(&repo), Some(Some(CHILD.into())));
    assert_eq!(run(&repo, &no_calls()).await.unwrap().id.as_str(), CHILD);
    assert_eq!(bound(&repo).as_deref(), Some(CHILD));
}

#[tokio::test]
async fn a_forgotten_request_forks_afresh() {
    let (_d, repo) = fork_repo();
    lost(&repo).await;
    recover(&repo, &label(), Recovery::Forget).unwrap();
    assert_eq!(intent(&repo), None);
    let acp = Fake::agy();
    run(&repo, &acp).await.unwrap();
    assert_eq!(acp.forks(), 1);
    assert_eq!(bound(&repo).as_deref(), Some(CHILD));
}

#[tokio::test]
async fn recovery_refuses_the_source_and_a_recorded_child() {
    let (_d, repo) = fork_repo();
    lost(&repo).await;
    let err = recover(&repo, &label(), Recovery::Adopt(SOURCE.into())).unwrap_err();
    assert!(format!("{err:#}").contains("source"), "{err:#}");
    assert_eq!(intent(&repo), Some(None));

    let (_d, repo) = fork_repo();
    let mut spec = agy_spec();
    spec.fork_request = Some(ForkRequest {
        child_id: Some(CHILD.into()),
    });
    save_fork_spec(&repo, &label(), &spec).unwrap();
    for r in [Recovery::Forget, Recovery::Adopt(CHILD.into())] {
        let err = recover(&repo, &label(), r).unwrap_err();
        assert!(format!("{err:#}").contains("already has child"), "{err:#}");
    }
}

#[test]
fn the_recorded_initialize_offers_fork_and_one_without_it_is_refused() {
    let init = recorded(INITIALIZE_REPLY)["result"].clone();
    offers_fork(&init).unwrap();
    let mut without = init.clone();
    without["agentCapabilities"]["sessionCapabilities"]
        .as_object_mut()
        .unwrap()
        .remove("fork");
    assert!(offers_fork(&without).is_err());
}

#[test]
fn the_recorded_fork_reply_names_its_child() {
    assert_eq!(child_of(&forked()), Some(CHILD));
}

/// Only agy's answer that it has no such source is a refusal before
/// acting; any other rejection, and any failure once the request was
/// written, may have forked.
#[test]
fn a_missing_source_is_refused_and_any_other_failure_after_sending_is_unknown() {
    let refused = |f: Failed| matches!(classify(f), CallError::Refused(_));
    let missing = recorded(MISSING_REPLY)["error"].clone();
    assert!(refused(Failed::Rejected(anyhow::anyhow!("x"), missing)));
    assert!(!refused(Failed::Rejected(
        anyhow::anyhow!("x"),
        json!({ "code": -32603, "message": "Internal error" })
    )));
    assert!(!refused(Failed::Rejected(
        anyhow::anyhow!("x"),
        json!({ "code": -32002, "message": "Resource busy" })
    )));
    assert!(!refused(Failed::Sent(anyhow::anyhow!("timed out"))));
    assert!(refused(Failed::Unsent(anyhow::anyhow!("not started"))));
}

/// An executable standing in for `agy` at the process boundary: it
/// records its argv, cwd, environment and each request line, answers
/// `initialize` with `init` and `session/fork` with `fork`, or with
/// `fork` empty never answers it, leaving a grandchild in its group.
fn standing_in(init: &str, fork: &str) -> (tempfile::TempDir, Backend) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let program = root.join("agy");
    std::fs::write(root.join("init.json"), init).unwrap();
    std::fs::write(root.join("fork.json"), fork).unwrap();
    std::fs::write(
        &program,
        "#!/bin/sh\n\
         d=$(dirname \"$0\")\n\
         printf '%s\\n' \"$@\" > \"$d/args\"\n\
         pwd -P > \"$d/cwd\"\n\
         env > \"$d/env\"\n\
         IFS= read -r line; printf '%s\\n' \"$line\" >> \"$d/requests\"; cat \"$d/init.json\"\n\
         IFS= read -r line; printf '%s\\n' \"$line\" >> \"$d/requests\"\n\
         if [ -s \"$d/fork.json\" ]; then cat \"$d/fork.json\"; exit 0; fi\n\
         sleep 600 &\n\
         echo $! > \"$d/grandchild\"\n\
         wait\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    let backend = Backend {
        program: program.to_string_lossy().into_owned(),
        env: BTreeMap::from([
            ("PROFILE_MARK".to_string(), "p".to_string()),
            (
                crate::agent_env::ENV_CLANK_AGENT.to_string(),
                "foreign".to_string(),
            ),
        ]),
        cwd: work,
    };
    (dir, backend)
}

fn requests(dir: &tempfile::TempDir) -> Vec<Value> {
    std::fs::read_to_string(dir.path().join("requests"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn the_real_call_runs_the_profiles_agy_acp_and_answers_the_recorded_fork() {
    let (dir, backend) = standing_in(INITIALIZE_REPLY, FORK_REPLY);
    let result = Cli::default().fork(&backend, SOURCE).await.ok().unwrap();
    assert_eq!(child_of(&result), Some(CHILD));
    let read = |f: &str| std::fs::read_to_string(dir.path().join(f)).unwrap();
    assert_eq!(read("args"), "acp\n");
    assert_eq!(read("cwd").trim(), backend.cwd.to_str().unwrap());
    let env = read("env");
    assert!(env.lines().any(|l| l == "PROFILE_MARK=p"), "{env}");
    assert!(
        !env.lines()
            .any(|l| l.starts_with(&format!("{}=", crate::agent_env::ENV_CLANK_AGENT))),
        "the helper is no agent: {env}"
    );
    let sent = requests(&dir);
    assert_eq!(sent[0]["method"], "initialize");
    assert_eq!(sent[1]["method"], "session/fork");
    assert_eq!(
        sent[1]["params"],
        json!({ "sessionId": SOURCE, "cwd": backend.cwd, "mcpServers": [] })
    );
}

#[tokio::test]
async fn the_recorded_missing_source_answer_is_a_refusal() {
    let (_d, backend) = standing_in(INITIALIZE_REPLY, MISSING_REPLY);
    assert!(matches!(
        Cli::default().fork(&backend, SOURCE).await,
        Err(CallError::Refused(_))
    ));
}

#[tokio::test]
async fn an_agy_that_does_not_offer_fork_is_never_asked() {
    let mut init = recorded(INITIALIZE_REPLY);
    init["result"]["agentCapabilities"]
        .as_object_mut()
        .unwrap()
        .remove("sessionCapabilities");
    let (dir, backend) = standing_in(&format!("{init}\n"), FORK_REPLY);
    assert!(matches!(
        Cli::default().fork(&backend, SOURCE).await,
        Err(CallError::Refused(_))
    ));
    assert_eq!(requests(&dir).len(), 1, "only initialize was sent");
}

#[tokio::test]
async fn an_agy_that_cannot_start_is_a_refusal() {
    let backend = Backend {
        program: "/nonexistent/agy".into(),
        env: BTreeMap::new(),
        cwd: std::env::temp_dir(),
    };
    assert!(matches!(
        Cli::default().fork(&backend, SOURCE).await,
        Err(CallError::Refused(_))
    ));
}

/// A fork that never answers is unknown, and the helper's whole group,
/// a grandchild included, is killed when the budget runs out.
#[tokio::test]
async fn an_unanswered_fork_is_unknown_and_its_group_is_killed() {
    let (dir, backend) = standing_in(INITIALIZE_REPLY, "");
    let cli = Cli {
        budget: Duration::from_secs(2),
    };
    let err = match cli.fork(&backend, SOURCE).await {
        Err(CallError::Unknown(e)) => e,
        Err(CallError::Refused(e)) => panic!("refused: {e:#}"),
        Ok(v) => panic!("answered {v}"),
    };
    assert!(format!("{err:#}").contains("timed out"), "{err:#}");
    let pid: i32 = std::fs::read_to_string(dir.path().join("grandchild"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while crate::signal::probe_process(pid) != crate::signal::Probe::Gone {
        assert!(
            std::time::Instant::now() < deadline,
            "grandchild {pid} outlived the call"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
