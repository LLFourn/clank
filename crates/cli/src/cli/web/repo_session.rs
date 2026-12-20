//! The repo half of a web session. Only this process reads the repo,
//! harness bindings, generated pages, or agent panes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use clank_web::bridge::{Action, ActionResult, Backend, Snapshot, Update};
use clank_web::request::{BrowserReply, BrowserRequest, Content};
use tokio::sync::{broadcast, watch};

use super::{AgentAsk, Blocking, Feed, Pages, Panes, QueueAsk, Reopener, Site, StashAsk};
use crate::cli::open_zellij::PaneWrite;

pub(crate) struct RepoSession {
    repo: PathBuf,
    home: Option<PathBuf>,
    panes: Arc<dyn Panes>,
    feed: Feed,
    reopen: Option<Reopener>,
    blocking: Arc<Blocking>,
    cancelled: watch::Receiver<bool>,
    questions: Option<Arc<super::native_questions::Owners>>,
    claude_questions: Option<Arc<super::claude_questions::Registry>>,
    agy_questions: Option<Arc<super::agy_questions::Registry>>,
    images: super::transcript_images::Images,
    verify: Option<tokio::sync::mpsc::UnboundedSender<super::Verify>>,
    site: Site,
}

impl RepoSession {
    pub(crate) fn new(
        repo: PathBuf,
        home: Option<PathBuf>,
        panes: Arc<dyn Panes>,
        feed: Feed,
        reopen: Option<Reopener>,
        blocking: Arc<Blocking>,
        cancelled: watch::Receiver<bool>,
    ) -> Self {
        Self {
            site: Site::of(&repo),
            repo,
            home,
            panes,
            feed,
            reopen,
            blocking,
            cancelled,
            questions: None,
            claude_questions: None,
            agy_questions: None,
            images: Default::default(),
            verify: None,
        }
    }

    /// Where the site's pages are read from.
    pub(crate) fn with_site(mut self, site: Site) -> Self {
        self.site = site;
        self
    }

    /// Where `verify` requests go: the pane supervisor.
    pub(crate) fn with_verify(
        mut self,
        verify: tokio::sync::mpsc::UnboundedSender<super::Verify>,
    ) -> Self {
        self.verify = Some(verify);
        self
    }
    pub(crate) fn with_questions(
        mut self,
        questions: Arc<super::native_questions::Owners>,
    ) -> Self {
        self.questions = Some(questions);
        self
    }

    pub(crate) fn with_claude_questions(
        mut self,
        registry: Arc<super::claude_questions::Registry>,
    ) -> Self {
        self.claude_questions = Some(registry);
        self
    }

    pub(crate) fn with_agy_questions(
        mut self,
        registry: Arc<super::agy_questions::Registry>,
    ) -> Self {
        self.agy_questions = Some(registry);
        self
    }
    async fn execute(&self, request: BrowserRequest) -> BrowserReply {
        if *self.cancelled.borrow() {
            return plain(503, "the repo connector is stopping");
        }
        match request {
            BrowserRequest::TranscriptImage { ask } => {
                self.images.get(&self.feed, &self.blocking, ask).await
            }
            BrowserRequest::QuestionReconnect { ask } => match &self.questions {
                Some(questions) => questions.reconnect(ask),
                None => plain(409, "native question recovery is unavailable"),
            },
            BrowserRequest::QuestionAnswer { ask }
                if self
                    .agy_questions
                    .as_ref()
                    .is_some_and(|a| a.owns(&ask.agent)) =>
            {
                self.agy_questions.as_ref().unwrap().answer(ask).await
            }
            BrowserRequest::QuestionAnswer { ask }
                if self
                    .claude_questions
                    .as_ref()
                    .is_some_and(|c| c.owns(&ask.agent)) =>
            {
                self.claude_questions.as_ref().unwrap().answer(ask).await
            }
            BrowserRequest::QuestionAnswer { ask } => match &self.questions {
                Some(questions) => questions.answer(ask).await,
                None => plain(409, "native question answers are unavailable"),
            },
            // Registered and answered at once: the answer is a later
            // `confirmed` frame, because this connector handles one
            // request at a time and a held reply would stall it.
            BrowserRequest::Verify {
                tab,
                id,
                panes,
                retry,
            } => match &self.verify {
                Some(verify)
                    if verify
                        .send(super::Verify {
                            tab,
                            id,
                            panes,
                            retry,
                        })
                        .is_ok() =>
                {
                    plain(204, "")
                }
                _ => plain(409, "screen verification is unavailable"),
            },
            BrowserRequest::Say {
                pane,
                label,
                session,
                text,
            } => self.input(pane, label, session, Some(text)).await,
            BrowserRequest::Stop {
                pane,
                label,
                session,
            } => self.input(pane, label, session, None).await,
            BrowserRequest::Queue { ask } => {
                let Ok(ask) = serde_json::from_value::<QueueAsk>(ask) else {
                    return plain(400, "invalid queue action");
                };
                let repo = self.repo.clone();
                answer_optional(
                    self.blocking
                        .run(move || super::perform_queue_action(&repo, ask))
                        .await,
                    "the queue action panicked",
                )
            }
            BrowserRequest::Stash { ask } => {
                let Ok(ask) = serde_json::from_value::<StashAsk>(ask) else {
                    return plain(400, "invalid stash action");
                };
                let repo = self.repo.clone();
                let runtime = tokio::runtime::Handle::current();
                answer_optional(
                    self.blocking
                        .run(move || super::perform_stash_action(&repo, ask, &runtime))
                        .await,
                    "the stash action panicked",
                )
            }
            BrowserRequest::Agent { ask } => {
                let Ok(ask) = serde_json::from_value::<AgentAsk>(ask) else {
                    return plain(400, "invalid agent action");
                };
                let repo = self.repo.clone();
                let home = self.home.clone();
                answer_unit(
                    self.blocking
                        .run(move || super::perform_agent_action(&repo, home.as_deref(), ask))
                        .await,
                    "the agent action panicked",
                )
            }
            BrowserRequest::AgentCandidates => {
                let home = self.home.clone();
                match self
                    .blocking
                    .run(move || super::library_candidates(home.as_deref()))
                    .await
                {
                    Some(Ok(value)) => json(200, value.to_string()),
                    Some(Err(error)) => conflict(error),
                    None => plain(500, "the agent library read panicked"),
                }
            }
            BrowserRequest::BlockAnswer {
                name,
                occurrence,
                question,
                answer,
            } => {
                let repo = self.repo.clone();
                answer_unit(
                    self.blocking
                        .run(move || {
                            crate::cli::block::answer_block(
                                &repo,
                                &name,
                                &answer,
                                Some(crate::cli::block::Shown {
                                    occurrence: occurrence.as_deref(),
                                    question: &question,
                                }),
                            )
                            .map(|_| ())
                        })
                        .await,
                    "the block answer panicked",
                )
            }
            BrowserRequest::Reopen { label } => self.reopen(label).await,
            BrowserRequest::TerminalHistory { pane, label } => self.history(pane, label).await,
            BrowserRequest::Site { path } => {
                let pages = Pages {
                    repo: self.repo.clone(),
                    site: self.site.served(),
                };
                match self
                    .blocking
                    .run(move || super::site_content(&pages, &path))
                    .await
                {
                    Some((status, body, mime)) => {
                        let content = match mime {
                            "text/html; charset=utf-8" => Content::Html,
                            "text/css; charset=utf-8" => Content::Css,
                            _ => Content::Plain,
                        };
                        BrowserReply {
                            status,
                            content,
                            body,
                        }
                    }
                    None => plain(500, "the page render panicked"),
                }
            }
        }
    }

    async fn input(
        &self,
        pane: String,
        label: String,
        expected_session: Option<String>,
        text: Option<String>,
    ) -> BrowserReply {
        let repo = self.repo.clone();
        let panes = self.panes.clone();
        let result = self
            .blocking
            .run(move || {
                check_target(&repo, &*panes, &pane, &label, expected_session.as_deref())
                    .map_err(|error| PaneWrite::NotStarted(format!("{error:#}")))?;
                match text {
                    Some(text) => panes.say(&pane, &text),
                    None => panes.stop(&pane),
                }
            })
            .await;
        pane_reply(result)
    }

    /// Answered here rather than as a later frame: only the asking page
    /// wants it, and `HISTORY_DEADLINE` bounds how long it holds the
    /// connector.
    async fn history(&self, pane: String, label: String) -> BrowserReply {
        if self.feed.pane_label(&pane).as_deref() != Some(label.as_str()) {
            return BrowserReply::refused(format!(
                "the pane for `{label}` changed before its history was asked for"
            ));
        }
        let panes = self.panes.clone();
        let read = self
            .blocking
            .run({
                let pane = pane.clone();
                move || panes.history(&pane, HISTORY_LINES, HISTORY_DEADLINE)
            })
            .await;
        match read {
            Some(Some(lines)) => {
                let (lines, older) = bounded_history(lines);
                json(
                    200,
                    serde_json::json!({"pane": pane, "lines": lines, "older": older}).to_string(),
                )
            }
            Some(None) => {
                BrowserReply::refused(format!("zellij did not return `{label}`'s scrollback"))
            }
            None => plain(500, "the history read panicked"),
        }
    }

    async fn reopen(&self, label: String) -> BrowserReply {
        let Some(reopen) = self.reopen.as_ref() else {
            return json(
                503,
                serde_json::json!({"why":"the TUI pane reconciler is unavailable"}).to_string(),
            );
        };
        let parsed = match clank_core::ids::AgentLabel::parse(&label) {
            Ok(label) => label,
            Err(error) => {
                return BrowserReply::refused(format!("invalid agent label: {error}"));
            }
        };
        let repo = self.repo.clone();
        let present = self
            .blocking
            .run(move || -> anyhow::Result<bool> {
                Ok(crate::agent_store::load_repo_config_required(&repo)?
                    .agents
                    .contains_key(&parsed))
            })
            .await;
        match present {
            Some(Ok(true)) => {}
            Some(Ok(false)) => {
                return BrowserReply::refused(format!("`{label}` is no longer on the roster"));
            }
            Some(Err(error)) => return conflict(error),
            None => return plain(500, "the roster read panicked"),
        }
        if self.feed.has_live_pane(&label) {
            return BrowserReply::refused(format!("`{label}` already has a live pane"));
        }
        match tokio::time::timeout(std::time::Duration::from_secs(30), reopen(label)).await {
            Ok(Ok(Ok(message))) => json(200, serde_json::json!({"message":message}).to_string()),
            Ok(Ok(Err(why))) => BrowserReply::refused(why),
            // The reconciler had the request by then and may still
            // open the pane, so neither is a refusal.
            Ok(Err(_)) => BrowserReply::outcome_unknown("the TUI pane reconciler stopped"),
            Err(_) => BrowserReply::outcome_unknown("the TUI pane reconciler did not answer"),
        }
    }
}

#[async_trait]
impl Backend for RepoSession {
    async fn subscribe_with_snapshot(&self) -> (Snapshot, broadcast::Receiver<Update>) {
        // Attached again after an absence: whatever changed meanwhile is
        // listed, and reaches the viewers as an update.
        self.feed.relist();
        self.feed.bridge_connect()
    }

    async fn dispatch(&self, action: Action) -> ActionResult {
        let request = match BrowserRequest::from_action(action) {
            Ok(request) => request,
            Err(error) => {
                return ActionResult::Refused {
                    why: format!("{error:#}"),
                };
            }
        };
        let reply = self.execute(request).await;
        ActionResult::Completed {
            value: reply.into_value(),
        }
    }

    async fn upload(&self, media_type: String, bytes: Vec<u8>) -> ActionResult {
        if *self.cancelled.borrow() {
            return ActionResult::Refused {
                why: "the repo connector is stopping".into(),
            };
        }
        let repo = self.repo.clone();
        let result = self
            .blocking
            .run(move || store_attachment(&repo, &media_type, &bytes))
            .await;
        let reply = match result {
            Some(Ok(path)) => json(200, serde_json::json!({"path":path}).to_string()),
            Some(Err(error)) => plain(500, format!("cannot keep the attachment: {error:#}")),
            None => plain(500, "the attachment write panicked"),
        };
        ActionResult::Completed {
            value: reply.into_value(),
        }
    }
}

fn store_attachment(repo: &Path, media_type: &str, bytes: &[u8]) -> anyhow::Result<String> {
    let _permit = crate::upgrade::writing()?;
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len() <= clank_web::bridge::MAX_UPLOAD_BYTES,
        "invalid attachment size"
    );
    let dir = repo.join(".clank/attachments");
    std::fs::create_dir_all(&dir)?;
    let ext = super::extension_for(media_type);
    for _ in 0..64 {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|error| anyhow::anyhow!("random attachment name unavailable: {error}"))?;
        let name = nonce
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let path = dir.join(format!("{name}.{ext}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write as _;
                if let Err(error) = file.write_all(bytes) {
                    let _ = std::fs::remove_file(&path);
                    return Err(error.into());
                }
                super::prune_attachments(&dir);
                return Ok(path
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("the attachment path is not text"))?
                    .to_owned());
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("cannot find a free attachment name")
}

/// Lines of scrollback asked of zellij, which bounds what it sends.
const HISTORY_LINES: std::num::NonZeroUsize = std::num::NonZeroUsize::new(1000).unwrap();
/// Bytes of history sent to a browser; a styled line can run to kilobytes.
const HISTORY_BYTES: usize = 256 * 1024;
const HISTORY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// The newest of `lines` that fit `HISTORY_BYTES`, and whether older
/// output may exist that is not among them.
fn bounded_history(mut lines: Vec<String>) -> (Vec<String>, bool) {
    let mut older = lines.len() >= HISTORY_LINES.get();
    let mut total = 0;
    let keep = lines
        .iter()
        .rev()
        .take_while(|line| {
            total += line.len() + 1;
            total <= HISTORY_BYTES
        })
        .count();
    if keep < lines.len() {
        lines.drain(..lines.len() - keep);
        older = true;
    }
    (lines, older)
}

fn check_target(
    repo: &Path,
    panes: &dyn Panes,
    pane: &str,
    label: &str,
    expected_session: Option<&str>,
) -> anyhow::Result<()> {
    let table = panes
        .table()
        .ok_or_else(|| anyhow::anyhow!("zellij did not answer"))?;
    anyhow::ensure!(
        table
            .iter()
            .any(|row| row.id == pane && row.label == label && !row.exited),
        "the pane for `{label}` changed before the action arrived"
    );
    let label = clank_core::ids::AgentLabel::parse(label)?;
    crate::agent_store::resolve_tool(repo, &label)?;
    let current = crate::agent_store::binding(repo, &label)?.map(|session| session.id.to_string());
    anyhow::ensure!(
        current.as_deref() == expected_session,
        "the agent session changed before the action arrived"
    );
    Ok(())
}

fn plain(status: u16, body: impl Into<String>) -> BrowserReply {
    BrowserReply {
        status,
        content: Content::Plain,
        body: body.into(),
    }
}

fn json(status: u16, body: String) -> BrowserReply {
    BrowserReply {
        status,
        content: Content::Json,
        body,
    }
}

fn conflict(error: anyhow::Error) -> BrowserReply {
    BrowserReply::refused(format!("{error:#}"))
}

/// The answer to a say or stop: a refusal only while nothing reached the
/// pane. A panic may have come after its write began.
fn pane_reply(result: Option<Result<(), PaneWrite>>) -> BrowserReply {
    match result {
        Some(Ok(())) => plain(204, ""),
        Some(Err(PaneWrite::NotStarted(why))) => BrowserReply::refused(why),
        Some(Err(PaneWrite::Unknown(why))) => BrowserReply::outcome_unknown(why),
        None => BrowserReply::outcome_unknown("the pane action panicked"),
    }
}

fn answer_unit(result: Option<anyhow::Result<()>>, panic: &str) -> BrowserReply {
    match result {
        Some(Ok(())) => plain(204, ""),
        Some(Err(error)) => conflict(error),
        None => plain(500, panic),
    }
}

fn answer_optional(
    result: Option<anyhow::Result<Option<serde_json::Value>>>,
    panic: &str,
) -> BrowserReply {
    match result {
        Some(Ok(None)) => plain(204, ""),
        Some(Ok(Some(value))) => json(200, value.to_string()),
        Some(Err(error)) => conflict(error),
        None => plain(500, panic),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use clank_core::ids::{AgentLabel, SessionId};
    use clank_core::vocab::Tool;
    use clank_web::bridge::{ActionResult, Backend};
    use clank_web::request::{BrowserReply, BrowserRequest};

    use super::{Blocking, Feed, Panes, RepoSession};
    use crate::cli::open_zellij::{PaneMeta, PaneWrite, SubscribeChild};

    struct FakePanes {
        table: Mutex<Vec<PaneMeta>>,
        sent: Mutex<Vec<String>>,
        next: Mutex<Option<Write>>,
    }

    /// How the next say or stop ends, when not as a delivery.
    enum Write {
        Fails(PaneWrite),
        Panics,
    }

    impl FakePanes {
        fn write(&self) -> Result<(), PaneWrite> {
            let next = self.next.lock().unwrap().take();
            match next {
                None => Ok(()),
                Some(Write::Fails(failed)) => Err(failed),
                Some(Write::Panics) => panic!("the pane write panicked"),
            }
        }
    }

    impl Panes for FakePanes {
        fn session(&self) -> &str {
            "fixture"
        }
        fn table(&self) -> Option<Vec<PaneMeta>> {
            Some(self.table.lock().unwrap().clone())
        }
        fn subscribe(&self, _: &[String]) -> Option<SubscribeChild> {
            None
        }
        fn say(&self, _: &str, text: &str) -> Result<(), PaneWrite> {
            self.write()?;
            self.sent.lock().unwrap().push(text.into());
            Ok(())
        }
        fn stop(&self, _: &str) -> Result<(), PaneWrite> {
            self.write()
        }
    }

    fn reply(result: ActionResult) -> BrowserReply {
        match result {
            ActionResult::Completed { value } => BrowserReply::from_value(value).unwrap(),
            ActionResult::Refused { why } => panic!("unexpected refusal: {why}"),
        }
    }

    fn git_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        for args in [
            vec!["init", "--quiet", "--initial-branch=main"],
            vec!["config", "user.email", "t@t"],
            vec!["config", "user.name", "t"],
        ] {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(repo.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        repo
    }

    fn backend(repo: &Path, home: Option<&Path>) -> RepoSession {
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        RepoSession::new(
            repo.to_path_buf(),
            home.map(Path::to_path_buf),
            Arc::new(FakePanes {
                table: Mutex::new(Vec::new()),
                sent: Mutex::new(Vec::new()),
                next: Mutex::new(None),
            }),
            Feed::new(),
            None,
            Arc::new(Blocking::default()),
            cancelled,
        )
    }

    async fn ask(backend: &RepoSession, request: BrowserRequest) -> BrowserReply {
        reply(backend.dispatch(request.into_action()).await)
    }

    #[tokio::test]
    async fn queue_edits_use_the_named_handle_and_refuse_stale_revisions() {
        let repo = git_repo();
        let backend = backend(repo.path(), None);
        let queue = |ask| BrowserRequest::Queue { ask };
        let added = ask(&backend, queue(serde_json::json!({"do":"add","name":"later","priority":500,"body":"First draft\n"}))).await;
        assert_eq!(added.status, 200);
        let added: serde_json::Value = serde_json::from_str(&added.body).unwrap();
        assert_eq!(added["handle"], "500-later");
        assert_eq!(added["page"], "queue/500-later.html");
        let opened = ask(
            &backend,
            queue(serde_json::json!({"do":"open","handle":"500-later"})),
        )
        .await;
        assert_eq!(opened.status, 200);
        let opened: serde_json::Value = serde_json::from_str(&opened.body).unwrap();
        let original = opened["body"].as_str().unwrap();
        let revision = opened["revision"].as_str().unwrap();
        assert_eq!(
            ask(&backend, queue(serde_json::json!({"do":"save","handle":"500-later","original":original,"revision":revision,"body":"# later\nRevised\n"}))).await.status,
            204
        );
        let stale = ask(
            &backend,
            queue(serde_json::json!({"do":"save","handle":"500-later","original":original,"revision":revision,"body":"# later\nOld tab\n"})),
        )
        .await;
        assert_eq!(stale.status, 409);
        assert!(stale.body.contains("changed since it was opened"));
        let moved = ask(
            &backend,
            queue(serde_json::json!({"do":"priority","handle":"500-later","priority":100})),
        )
        .await;
        assert_eq!(moved.status, 200);
        let moved: serde_json::Value = serde_json::from_str(&moved.body).unwrap();
        assert_eq!(moved["handle"], "100-later");
        assert_eq!(moved["page"], "queue/100-later.html");
        assert!(repo.path().join(".clank/queue/100-later.md").exists());
        assert_eq!(
            ask(
                &backend,
                queue(serde_json::json!({"do":"unqueue","handle":"500-later"}))
            )
            .await
            .status,
            409,
            "moving a handle must not select another file"
        );
        assert_eq!(
            ask(
                &backend,
                queue(serde_json::json!({"do":"unqueue","handle":"100-later"}))
            )
            .await
            .status,
            204
        );
        assert!(repo.path().join(".clank/drafts/later.md").exists());
    }

    /// A stashed plan `foo` in `path`, with its record's path and record.
    fn stash_foo(path: &Path) -> (std::path::PathBuf, crate::cli::stash::StashRecord) {
        let git = |args: &[&str]| -> String {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        std::fs::create_dir_all(path.join(".clank/plans")).unwrap();
        std::fs::write(
            path.join(".clank/.gitignore"),
            "/stash/\n/shelved/\n/cache/\n",
        )
        .unwrap();
        std::fs::write(
            path.join(".clank/config.json"),
            r#"{"agents":{"claude":{"tool":"claude","role":"master"}}}"#,
        )
        .unwrap();
        std::fs::write(path.join("base.rs"), "// base\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "-m", "base"]);
        std::fs::write(
            path.join(".clank/plans/foo.md"),
            "# foo\n\nthe stashed plan\n",
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "-m", "[foo] intro"]);
        let sha = git(&["rev-parse", "HEAD"]);
        git(&["update-ref", "refs/clank/stash/foo", &sha]);
        git(&["reset", "--hard", "HEAD^"]);
        let record_path = path.join(".clank/stash/foo.json");
        std::fs::create_dir_all(record_path.parent().unwrap()).unwrap();
        let record = crate::cli::stash::StashRecord {
            shas: vec![sha],
            git_ref: "refs/clank/stash/foo".into(),
            waiting_for: None,
        };
        std::fs::write(&record_path, serde_json::to_string(&record).unwrap()).unwrap();
        (record_path, record)
    }

    /// A TUI kept up on a replaced build for its remote restores no
    /// stash for that remote: a person's input is all it carries.
    #[test]
    fn a_host_kept_up_for_its_remote_restores_no_stash() {
        use crate::upgrade::tests::{AsProcess, Installed};
        use crate::upgrade::{Hosting, Mover};
        let repo = git_repo();
        let path = repo.path();
        stash_foo(path);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let open = super::super::StashAsk::Open { stem: "foo".into() };
        let opened = super::super::perform_stash_action(path, open, runtime.handle())
            .unwrap()
            .unwrap();
        let installed = Installed::current();
        let authority = installed.authority();
        let _as = AsProcess::of(&authority);
        installed.replace(1);
        Mover::new(authority.clone()).pass(Hosting::Remote, |_| panic!("it was replaced"));
        assert!(authority.remote_input().is_ok());

        let restore = super::super::StashAsk::Restore {
            stem: "foo".into(),
            revision: opened["revision"].as_str().unwrap().into(),
        };
        let why = super::super::perform_stash_action(path, restore, runtime.handle()).unwrap_err();
        assert!(
            format!("{why:#}").contains(crate::upgrade::STALE_BADGE),
            "{why:#}"
        );
        assert!(!path.join(".clank/plans/foo.md").exists());
        assert!(path.join(".clank/stash/foo.json").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stash_restore_requires_the_opened_revision_and_restores_locally() {
        let repo = git_repo();
        let path = repo.path();
        let (record_path, record) = stash_foo(path);
        let backend = backend(path, None);
        let stash = |ask| BrowserRequest::Stash { ask };
        let opened = ask(
            &backend,
            stash(serde_json::json!({"do":"open","stem":"foo"})),
        )
        .await;
        assert_eq!(opened.status, 200);
        let opened: serde_json::Value = serde_json::from_str(&opened.body).unwrap();
        assert_eq!(opened["body"], "# foo\n\nthe stashed plan\n");
        let revision = opened["revision"].as_str().unwrap();
        std::fs::write(
            &record_path,
            serde_json::to_string(&crate::cli::stash::StashRecord {
                waiting_for: Some("later".into()),
                ..record
            })
            .unwrap(),
        )
        .unwrap();
        let stale = ask(
            &backend,
            stash(serde_json::json!({"do":"restore","stem":"foo","revision":revision})),
        )
        .await;
        assert_eq!(stale.status, 409);
        assert!(stale.body.contains("changed since it was opened"));
        let fresh = ask(
            &backend,
            stash(serde_json::json!({"do":"open","stem":"foo"})),
        )
        .await;
        let fresh: serde_json::Value = serde_json::from_str(&fresh.body).unwrap();
        let restored = ask(
            &backend,
            stash(serde_json::json!({"do":"restore","stem":"foo","revision":fresh["revision"]})),
        )
        .await;
        assert_eq!(restored.status, 204, "{}", restored.body);
        assert_eq!(
            std::fs::read_to_string(path.join(".clank/plans/foo.md")).unwrap(),
            "# foo\n\nthe stashed plan\n"
        );
        assert_eq!(
            ask(
                &backend,
                stash(
                    serde_json::json!({"do":"restore","stem":"foo","revision":fresh["revision"]})
                )
            )
            .await
            .status,
            409
        );
    }

    /// Test 2, the browser half: the browser has no nudge, so the shared
    /// operation's refusal is what it gets, and the block stays open.
    #[tokio::test]
    async fn the_browser_cannot_answer_a_permission_block() {
        let repo = git_repo();
        let claude = AgentLabel::parse("claude").unwrap();
        crate::cli::block::ask_with(
            repo.path(),
            Some(&claude),
            "push",
            "git push fork was refused",
            &crate::cli::block::Kind::Permission { suggestion: None },
        )
        .unwrap();
        let shown = crate::cli::block::scan_blocks(repo.path()).remove(0);
        let backend = backend(repo.path(), None);
        let reply = ask(
            &backend,
            BrowserRequest::BlockAnswer {
                name: "push".into(),
                occurrence: shown.occurrence,
                question: shown.question,
                answer: "yes".into(),
            },
        )
        .await;
        assert_eq!(reply.status, 409, "{}", reply.body);
        assert!(reply.body.contains("--nudge"), "{}", reply.body);
        let after = crate::cli::block::scan_blocks(repo.path()).remove(0);
        assert_eq!((after.answer, after.nudge), (None, None));
    }

    #[tokio::test]
    async fn block_answers_require_the_current_question_and_are_single_use() {
        let repo = git_repo();
        crate::cli::block::asked(repo.path(), "claude", "why", "Which option?");
        let backend = backend(repo.path(), None);
        let answer = |question: &str, answer: &str| BrowserRequest::BlockAnswer {
            name: "why".into(),
            occurrence: None,
            question: question.into(),
            answer: answer.into(),
        };
        assert_eq!(
            ask(&backend, answer("Which option?", " ")).await.status,
            409
        );
        assert_eq!(
            ask(&backend, answer("Old question", "yes")).await.status,
            409
        );
        assert_eq!(
            ask(&backend, answer("Which option?", "yes")).await.status,
            204
        );
        assert_eq!(
            ask(&backend, answer("Which option?", "no")).await.status,
            409
        );
        assert_eq!(
            crate::cli::block::scan_blocks(repo.path())[0]
                .answer
                .as_deref(),
            Some("yes")
        );
    }

    /// A form shows one ask. Once the agent re-asks the name, even with
    /// the very same question, the old form's answer is refused and the
    /// new ask stays owed to the human.
    #[tokio::test]
    async fn a_stale_form_cannot_answer_an_identical_re_ask() {
        let repo = git_repo();
        let claude = AgentLabel::parse("claude").unwrap();
        let backend = backend(repo.path(), None);
        let shown = || {
            let blocks = crate::cli::block::scan_blocks(repo.path());
            let crate::cli::block::BlockEntry {
                occurrence,
                question,
                ..
            } = blocks.into_iter().next().expect("one block");
            (occurrence, question)
        };
        let answer =
            |(occurrence, question): (Option<String>, String)| BrowserRequest::BlockAnswer {
                name: "why".into(),
                occurrence,
                question,
                answer: "yes".into(),
            };
        crate::cli::block::ask(repo.path(), &claude, "why", "Which option?").unwrap();
        let first = shown();
        crate::cli::block::answer_block(repo.path(), "why", "previous decision", None).unwrap();
        crate::cli::block::test_complete(repo.path(), "why");
        crate::cli::block::ask(repo.path(), &claude, "why", "Which option?").unwrap();
        let second = shown();
        assert_eq!(first.1, second.1, "the same question text");

        let stale = ask(&backend, answer(first)).await;
        assert_eq!(stale.status, 409, "{}", stale.body);
        assert_eq!(
            crate::cli::block::scan_blocks(repo.path())[0].answer,
            None,
            "the re-ask is still owed to the human"
        );
        assert_eq!(ask(&backend, answer(second)).await.status, 204);
        assert_eq!(
            crate::cli::block::scan_blocks(repo.path())[0]
                .answer
                .as_deref(),
            Some("yes")
        );
    }

    #[tokio::test]
    async fn roster_actions_keep_the_agents_existing_binding() {
        let repo = git_repo();
        let home = tempfile::tempdir().unwrap();
        let backend = backend(repo.path(), Some(home.path()));
        let agent = |ask| BrowserRequest::Agent { ask };
        for (label, tool) in [("codex", "codex"), ("grok", "grok")] {
            assert_eq!(
                ask(
                    &backend,
                    agent(
                        serde_json::json!({"do":"add","label":label,"tool":tool,"review":"commit"})
                    )
                )
                .await
                .status,
                204
            );
        }
        let codex = AgentLabel::parse("codex").unwrap();
        crate::agent_store::bind_session_to_agent(
            repo.path(),
            &codex,
            Tool::Codex,
            &SessionId::parse("bound-session").unwrap(),
        )
        .unwrap();
        assert_eq!(
            ask(
                &backend,
                agent(serde_json::json!({"do":"promote","label":"codex"}))
            )
            .await
            .status,
            204
        );
        assert_eq!(
            ask(
                &backend,
                agent(serde_json::json!({"do":"review","label":"grok","review":"gate"}))
            )
            .await
            .status,
            204
        );
        let roster = crate::agent_store::load_repo_config_required(repo.path()).unwrap();
        assert_eq!(
            roster.agents[&codex].role,
            crate::cli::teams_config::RosterRole::Master
        );
        assert_eq!(
            roster.agents[&AgentLabel::parse("grok").unwrap()].role,
            crate::cli::teams_config::RosterRole::Gate
        );
        assert_eq!(
            crate::agent_store::binding(repo.path(), &codex)
                .unwrap()
                .unwrap()
                .id,
            SessionId::parse("bound-session").unwrap()
        );
        assert_eq!(
            ask(
                &backend,
                agent(serde_json::json!({"do":"remove","label":"codex"}))
            )
            .await
            .status,
            409
        );
        assert_eq!(
            ask(
                &backend,
                BrowserRequest::Reopen {
                    label: "grok".into()
                }
            )
            .await
            .status,
            503,
            "an unavailable TUI reconciler must be explicit"
        );
    }

    fn reopen_backend(dir: &Path, reopen: super::Reopener) -> RepoSession {
        std::fs::create_dir_all(dir.join(".clank")).unwrap();
        std::fs::write(
            dir.join(".clank/config.json"),
            r#"{"agents":{"grok":{"tool":"grok","role":"master"}}}"#,
        )
        .unwrap();
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        RepoSession::new(
            dir.to_path_buf(),
            None,
            Arc::new(FakePanes {
                table: Mutex::new(Vec::new()),
                sent: Mutex::new(Vec::new()),
                next: Mutex::new(None),
            }),
            Feed::new(),
            Some(reopen),
            Arc::new(Blocking::default()),
            cancelled,
        )
    }

    async fn reopen_grok(backend: &RepoSession) -> BrowserReply {
        reply(
            backend
                .dispatch(
                    BrowserRequest::Reopen {
                        label: "grok".into(),
                    }
                    .into_action(),
                )
                .await,
        )
    }

    #[tokio::test]
    async fn a_reconciler_that_drops_a_reopen_leaves_its_outcome_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let backend = reopen_backend(dir.path(), Arc::new(|_| tokio::sync::oneshot::channel().1));
        let answer = reopen_grok(&backend).await;
        assert_eq!(answer.status, 500);
        assert!(
            answer.body.contains(r#""code":"outcome_unknown""#),
            "{}",
            answer.body
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconciler_that_never_answers_a_reopen_leaves_its_outcome_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let held = Arc::new(Mutex::new(Vec::new()));
        let keep = held.clone();
        let backend = reopen_backend(
            dir.path(),
            Arc::new(move |_| {
                let (sender, receiver) = tokio::sync::oneshot::channel();
                keep.lock().unwrap().push(sender);
                receiver
            }),
        );
        let answer = reopen_grok(&backend).await;
        assert_eq!(answer.status, 500);
        assert!(
            answer.body.contains(r#""code":"outcome_unknown""#),
            "{}",
            answer.body
        );
        assert_eq!(held.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn input_rechecks_the_pane_and_exact_binding_before_delivery() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".clank")).unwrap();
        std::fs::write(
            dir.path().join(".clank/config.json"),
            r#"{"agents":{"grok":{"tool":"grok","role":"master"}}}"#,
        )
        .unwrap();
        let panes = Arc::new(FakePanes {
            table: Mutex::new(vec![PaneMeta {
                id: "terminal_1".into(),
                label: "grok".into(),
                columns: 80,
                rows: 24,
                exited: false,
            }]),
            sent: Mutex::new(Vec::new()),
            next: Mutex::new(None),
        });
        let feed = Feed::new();
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        let backend = RepoSession::new(
            dir.path().to_path_buf(),
            None,
            panes.clone(),
            feed,
            None,
            Arc::new(Blocking::default()),
            cancelled,
        );
        let ask = |session| {
            BrowserRequest::Say {
                pane: "terminal_1".into(),
                label: "grok".into(),
                session,
                text: "hello".into(),
            }
            .into_action()
        };
        assert_eq!(reply(backend.dispatch(ask(None)).await).status, 204);

        let label = AgentLabel::parse("grok").unwrap();
        crate::agent_store::bind_session_to_agent(
            dir.path(),
            &label,
            Tool::Grok,
            &SessionId::parse("session_1").unwrap(),
        )
        .unwrap();
        assert_eq!(reply(backend.dispatch(ask(None)).await).status, 409);
        assert_eq!(
            reply(backend.dispatch(ask(Some("session_1".into()))).await).status,
            204
        );

        panes.table.lock().unwrap()[0].id = "terminal_2".into();
        assert_eq!(
            reply(backend.dispatch(ask(Some("session_1".into()))).await).status,
            409
        );
        assert_eq!(panes.sent.lock().unwrap().as_slice(), &["hello", "hello"]);

        std::fs::create_dir_all(dir.path().join(".clank/html")).unwrap();
        std::fs::write(dir.path().join(".clank/html/index.html"), "<h1>local</h1>").unwrap();
        let site = reply(
            backend
                .dispatch(
                    BrowserRequest::Site {
                        path: "index.html".into(),
                    }
                    .into_action(),
                )
                .await,
        );
        assert_eq!(site.status, 200);
        assert_eq!(site.content, clank_web::request::Content::Html);
        assert_eq!(site.body, "<h1>local</h1>");

        let uploaded = reply(
            backend
                .upload("image/png".into(), b"local bytes".to_vec())
                .await,
        );
        assert_eq!(uploaded.status, 200);
        let path = serde_json::from_str::<serde_json::Value>(&uploaded.body).unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(path.starts_with(dir.path().join(".clank/attachments").to_str().unwrap()));
        assert!(path.ends_with(".png"));
        assert_eq!(std::fs::read(path).unwrap(), b"local bytes");
    }

    /// Through the dispatcher, a say or stop that wrote nothing is clank's
    /// JSON refusal, and one that may have written, or panicked on the way,
    /// is clank's JSON `outcome_unknown`: both at statuses a tunnel's edge
    /// passes through with their body, never its 502.
    #[tokio::test]
    async fn a_failed_say_or_stop_answers_whether_anything_reached_the_pane() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".clank")).unwrap();
        std::fs::write(
            dir.path().join(".clank/config.json"),
            r#"{"agents":{"grok":{"tool":"grok","role":"master"}}}"#,
        )
        .unwrap();
        let panes = Arc::new(FakePanes {
            table: Mutex::new(vec![PaneMeta {
                id: "terminal_1".into(),
                label: "grok".into(),
                columns: 80,
                rows: 24,
                exited: false,
            }]),
            sent: Mutex::new(Vec::new()),
            next: Mutex::new(None),
        });
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        let backend = RepoSession::new(
            dir.path().to_path_buf(),
            None,
            panes.clone(),
            Feed::new(),
            None,
            Arc::new(Blocking::default()),
            cancelled,
        );
        let say = || BrowserRequest::Say {
            pane: "terminal_1".into(),
            label: "grok".into(),
            session: None,
            text: "hello".into(),
        };
        let stop = || BrowserRequest::Stop {
            pane: "terminal_1".into(),
            label: "grok".into(),
            session: None,
        };
        for request in [say, stop] {
            *panes.next.lock().unwrap() = Some(Write::Fails(PaneWrite::NotStarted(
                "a replaced build refuses".into(),
            )));
            let refused = ask(&backend, request()).await;
            assert_eq!(refused.status, 409);
            assert_eq!(
                body(&refused),
                serde_json::json!({"why":"a replaced build refuses"})
            );

            *panes.next.lock().unwrap() = Some(Write::Fails(PaneWrite::Unknown(
                "the transport timed out".into(),
            )));
            let unknown = ask(&backend, request()).await;
            assert_eq!(unknown.status, 500);
            assert_eq!(
                body(&unknown),
                serde_json::json!({"code":"outcome_unknown","why":"the transport timed out"})
            );

            *panes.next.lock().unwrap() = Some(Write::Panics);
            let panicked = ask(&backend, request()).await;
            assert_eq!(panicked.status, 500);
            assert_eq!(body(&panicked)["code"], "outcome_unknown");
        }

        panes.table.lock().unwrap()[0].id = "terminal_2".into();
        let moved = ask(&backend, say()).await;
        assert_eq!(moved.status, 409);
        assert!(body(&moved)["why"].as_str().unwrap().contains("changed"));
        assert!(panes.sent.lock().unwrap().is_empty());
    }

    fn body(answer: &BrowserReply) -> serde_json::Value {
        assert_eq!(
            answer.content,
            clank_web::request::Content::Json,
            "{answer:?}"
        );
        serde_json::from_str(&answer.body).unwrap()
    }

    struct HistoryPanes {
        held: Option<Vec<String>>,
        asked: Mutex<Vec<(String, usize)>>,
    }

    impl Panes for HistoryPanes {
        fn session(&self) -> &str {
            "fixture"
        }
        fn table(&self) -> Option<Vec<PaneMeta>> {
            None
        }
        fn subscribe(&self, _: &[String]) -> Option<SubscribeChild> {
            None
        }
        fn say(&self, _: &str, _: &str) -> Result<(), PaneWrite> {
            Ok(())
        }
        fn stop(&self, _: &str) -> Result<(), PaneWrite> {
            Ok(())
        }
        fn history(
            &self,
            pane: &str,
            lines: std::num::NonZeroUsize,
            _: std::time::Duration,
        ) -> Option<Vec<String>> {
            self.asked.lock().unwrap().push((pane.into(), lines.get()));
            self.held.clone()
        }
    }

    async fn ask_history(
        held: Option<Vec<String>>,
        pane: &str,
        label: &str,
    ) -> (BrowserReply, Vec<(String, usize)>) {
        let panes = Arc::new(HistoryPanes {
            held,
            asked: Mutex::new(Vec::new()),
        });
        let feed = Feed::new();
        feed.panes(vec![PaneMeta {
            id: "terminal_1".into(),
            label: "grok".into(),
            columns: 80,
            rows: 24,
            exited: false,
        }]);
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        let backend = RepoSession::new(
            std::path::PathBuf::from("/nonexistent"),
            None,
            panes.clone(),
            feed,
            None,
            Arc::new(Blocking::default()),
            cancelled,
        );
        let answer = reply(
            backend
                .dispatch(
                    BrowserRequest::TerminalHistory {
                        pane: pane.into(),
                        label: label.into(),
                    }
                    .into_action(),
                )
                .await,
        );
        let asked = panes.asked.lock().unwrap().clone();
        (answer, asked)
    }

    /// History is read only for the pane the page shows that agent in, and
    /// zellij is asked for the bounded count, never its whole scrollback.
    #[tokio::test]
    async fn history_is_read_for_the_shown_pane_within_the_bound() {
        let held = Some(vec!["\u{1b}[1mfirst\u{1b}[m".to_string(), "second".into()]);
        let (answer, asked) = ask_history(held.clone(), "terminal_1", "grok").await;
        assert_eq!(answer.status, 200);
        assert_eq!(
            body(&answer),
            serde_json::json!({"pane":"terminal_1","lines":["\u{1b}[1mfirst\u{1b}[m","second"],"older":false})
        );
        assert_eq!(
            asked,
            vec![("terminal_1".to_string(), super::HISTORY_LINES.get())]
        );

        for (pane, label) in [("terminal_2", "grok"), ("terminal_1", "codex")] {
            let (answer, asked) = ask_history(held.clone(), pane, label).await;
            assert_eq!(answer.status, 409, "{pane} {label}");
            assert!(body(&answer)["why"].as_str().unwrap().contains("changed"));
            assert!(asked.is_empty(), "{pane} {label}: zellij was asked");
        }
    }

    /// zellij not answering is a refusal that says so, not an empty history.
    #[tokio::test]
    async fn history_zellij_did_not_give_is_not_an_empty_one() {
        let (answer, _) = ask_history(None, "terminal_1", "grok").await;
        assert_eq!(answer.status, 409);
        assert!(
            body(&answer)["why"]
                .as_str()
                .unwrap()
                .contains("scrollback")
        );
        let (answer, _) = ask_history(Some(Vec::new()), "terminal_1", "grok").await;
        assert_eq!(answer.status, 200);
        assert_eq!(body(&answer)["lines"], serde_json::json!([]));
    }

    /// The newest lines are kept to the byte bound, and losing any, or
    /// zellij filling its line bound, says older output may exist.
    #[test]
    fn history_keeps_the_newest_lines_within_its_bytes() {
        let short = vec!["a".to_string(), "b".into()];
        assert_eq!(super::bounded_history(short.clone()), (short, false));

        let full = vec![String::new(); super::HISTORY_LINES.get()];
        assert!(super::bounded_history(full).1);

        let line = "x".repeat(1023);
        let big: Vec<String> = (0..300).map(|i| format!("{i:03}{line}")).collect();
        let (kept, older) = super::bounded_history(big);
        assert!(older);
        assert_eq!(kept.len(), super::HISTORY_BYTES / 1027);
        assert!(kept.last().unwrap().starts_with("299"));
        assert!(kept.iter().map(|l| l.len() + 1).sum::<usize>() <= super::HISTORY_BYTES);
    }
}
