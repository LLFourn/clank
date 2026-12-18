//! The remote switch: start an owned web host child and attach this
//! repo's session over the bridge. Switched off, or the TUI closed,
//! the connector and child are ended and joined.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::cli::web::BridgeInstance as Instance;
use crate::cli::web::Panes;

/// What the selected host source last said, as the row draws it.
enum Configured {
    /// Neither a tunnel nor an existing host is configured.
    Absent,
    /// A local tunnel or existing host is configured.
    Ready,
    /// A host is configured but could not be used — a retired
    /// provider, a config that will not parse. The reason is the
    /// operator's to see; "not configured" is not it.
    Broken(String),
}

enum Target {
    Local(
        Arc<dyn crate::cli::web::tunnel::Provider>,
        std::time::Duration,
    ),
    Existing(crate::cli::config::WebAttach),
}

/// What the row says beside `remote` when no host is configured.
const UNCONFIGURED: &str = "not configured";

/// And what the switch says when it is thrown anyway.
const UNCONFIGURED_HOW: &str = "No remote is configured, so there is nowhere to serve it.\n\n\
     Add a tunnel to ~/.clank/config.json, for example:\n\n\
     \"remote\": { \"tunnel\": { \"provider\": \"quick\" } }\n\n\
     `quick` needs no account, no domain and nothing installed; \
     `command` runs any binary that forwards the port. To attach to \
     an existing host, set web.attach in this repo's .clank/config.json.";

/// What the bar and the row draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Shown {
    #[default]
    Off,
    Starting,
    On,
    Stopping,
    Failed,
    /// No tunnel configured. The remote exists to be reached from
    /// elsewhere, and a page bound to loopback reaches nobody, so
    /// this is a state rather than a start that quietly serves
    /// nothing useful (the-tunnel-says-its-own-name).
    Unconfigured,
}

/// What a task or thread of the switch's reported back: the start it
/// was asked for came up, or did not; the stop it was asked for is
/// done; the browser could not be opened.
pub(super) enum Outcome {
    /// Boxed: an instance is the whole remote, and the other
    /// outcomes are a sentence.
    Started(Box<Instance>),
    StartFailed {
        why: String,
    },
    Stopped,
    BrowserFailed {
        why: String,
    },
}

/// A titled page for the operator, in the error overlay's shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Notice {
    pub(super) title: String,
    pub(super) message: String,
}

pub(super) type Report = Box<dyn FnMut(Outcome) + Send>;

/// How the browser is sent to a URL, injected so the switch is tested
/// without opening one. Nothing here may block the loop: a failure
/// comes back through the report.
pub(super) trait Opener: Send + 'static {
    fn open(&mut self, url: &str, report: Report);
}

/// Where the zellij side comes from when the switch is thrown: found
/// then, not at the TUI's start, so a TUI outside a session still
/// runs and the row says why the remote cannot.
pub(super) type PanesSource = Arc<dyn Fn() -> anyhow::Result<Arc<dyn Panes>> + Send + Sync>;

/// Where the tunnel provider comes from when the switch is thrown:
/// the user config as it is then, so a tunnel configured after the
/// TUI started is the next start's.
pub(super) type TunnelSource = Arc<
    dyn Fn() -> anyhow::Result<
            Option<(
                Arc<dyn crate::cli::web::tunnel::Provider>,
                std::time::Duration,
            )>,
        > + Send
        + Sync,
>;

fn configured_target(
    repo: &std::path::Path,
    tunnel: &TunnelSource,
) -> anyhow::Result<Option<Target>> {
    if let Some(attach) = crate::agent_store::load_repo_config_required(repo)?
        .web
        .and_then(|web| web.attach)
    {
        attach.validate()?;
        return Ok(Some(Target::Existing(attach)));
    }
    Ok(tunnel()?.map(|(provider, grace)| Target::Local(provider, grace)))
}

/// Starting and stopping are tasks in flight, held so the TUI's exit
/// can wait for them; the loop is never inside either (codex on
/// 55db154).
enum State {
    Off,
    Starting {
        task: tokio::task::JoinHandle<()>,
        /// Thrown to abandon a tunnel still coming up: the exit path
        /// does not wait out a connect that has stalled.
        abort: tokio::sync::watch::Sender<bool>,
    },
    On {
        instance: Box<Instance>,
    },
    Stopping {
        task: tokio::task::JoinHandle<()>,
    },
    /// `why` stays readable on the row after the overlay is gone.
    Failed {
        why: String,
    },
}

pub(super) type Minting = futures_util::future::BoxFuture<'static, anyhow::Result<String>>;

pub(super) struct Remote<O: Opener> {
    repo: PathBuf,
    home: Option<PathBuf>,
    panes: PanesSource,
    tunnel: TunnelSource,
    /// What the tunnel source last said. For DRAWING only — the row
    /// is painted far more often than the config changes, so it
    /// reads a remembered answer — and never for deciding whether a
    /// start is legal, which only the fresh read in the start task
    /// may decide (codex on 5149876).
    configured: std::cell::RefCell<Configured>,
    /// How long a stop lets the tasks end on their own; the production
    /// value, or a test's.
    grace: std::time::Duration,
    opener: O,
    state: State,
    /// Each start is a generation; an opener's word about an earlier
    /// one must not speak for the current one.
    generation: u64,
    outcomes: Arc<Mutex<Vec<(u64, Outcome)>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    reopen: Option<crate::cli::web::Reopener>,
    /// Kept after its instance is gone: a failure can quote one later.
    secrets: Vec<String>,
}

impl<O: Opener> Remote<O> {
    /// `wake` is called from a thread whenever an outcome is queued,
    /// so the loop turns and drains it.
    pub(super) fn new(
        repo: PathBuf,
        home: Option<PathBuf>,
        panes: PanesSource,
        grace: std::time::Duration,
        opener: O,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            repo,
            home,
            panes,
            tunnel: Arc::new(|| Ok(None)),
            configured: std::cell::RefCell::new(Configured::Absent),
            grace,
            opener,
            state: State::Off,
            generation: 0,
            outcomes: Arc::new(Mutex::new(Vec::new())),
            wake,
            reopen: None,
            secrets: Vec::new(),
        }
    }

    /// Forward web reopen requests to this TUI's pane reconciler.
    pub(super) fn reopen_through(mut self, reopen: crate::cli::web::Reopener) -> Self {
        self.reopen = Some(reopen);
        self
    }

    /// Where the tunnel provider is read from at each start.
    pub(super) fn tunnel_from(mut self, source: TunnelSource) -> Self {
        self.tunnel = source;
        self.recheck_configured();
        self
    }

    /// Re-read what the tunnel source says. Cheap enough for a
    /// snapshot rebuild and far too dear for a frame, which is why
    /// the row reads a remembered answer. An error is KEPT as an
    /// error: a provider that is configured but cannot be built —
    /// a retired one, a config that will not parse — must not be
    /// reported as no tunnel at all (codex on 5149876).
    fn recheck_configured(&self) {
        *self.configured.borrow_mut() = match configured_target(&self.repo, &self.tunnel) {
            Ok(Some(_)) => Configured::Ready,
            Ok(None) => Configured::Absent,
            Err(e) => Configured::Broken(format!("{e:#}")),
        };
    }

    pub(super) fn shown(&self) -> Shown {
        match &self.state {
            State::Off => match &*self.configured.borrow() {
                Configured::Absent => Shown::Unconfigured,
                Configured::Broken(_) => Shown::Failed,
                Configured::Ready => Shown::Off,
            },
            State::Starting { .. } => Shown::Starting,
            State::On { instance } => {
                if instance.connection_problem().is_some() {
                    return Shown::Failed;
                }
                Shown::On
            }
            State::Stopping { .. } => Shown::Stopping,
            State::Failed { .. } => Shown::Failed,
        }
    }

    /// Whether a remote is up, coming up or going down: a session or
    /// tunnel that restarting this process would cut.
    pub(super) fn hosting(&self) -> bool {
        !matches!(self.state, State::Off | State::Failed { .. })
    }

    /// The address the remote serves at, while on: a base address only.
    pub(super) fn base_url(&self) -> Option<String> {
        match &self.state {
            State::On { instance } => Some(
                instance
                    .public_url
                    .clone()
                    .unwrap_or_else(|| instance.url.clone()),
            ),
            _ => None,
        }
    }

    /// Why the remote is not serving as it should, if it is not.
    pub(super) fn failure(&self) -> Option<String> {
        match &self.state {
            State::Failed { why } => Some(why.clone()),
            State::On { instance } => instance.connection_problem(),
            State::Off => match &*self.configured.borrow() {
                Configured::Broken(why) => Some(why.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// What the host would have its owner told, while it is on.
    pub(super) fn notice(&self) -> Option<String> {
        match &self.state {
            State::On { instance } => instance.notice(),
            _ => None,
        }
    }

    /// Every credential an instance of this remote has held.
    pub(super) fn secrets(&self) -> Vec<String> {
        self.secrets.clone()
    }

    /// What the row says beside the state: the URL when on, the
    /// reason when failed, nothing otherwise.
    pub(super) fn detail(&self) -> Option<String> {
        match &self.state {
            State::On { instance } => {
                let base = instance
                    .public_url
                    .clone()
                    .unwrap_or_else(|| instance.url.clone());
                let said = instance.connection_problem().or_else(|| instance.notice());
                Some(match said {
                    Some(said) => format!("{base} · {said}"),
                    None => base,
                })
            }
            State::Failed { why } => Some(why.clone()),
            State::Off => match &*self.configured.borrow() {
                Configured::Absent => Some(UNCONFIGURED.to_string()),
                Configured::Broken(why) => Some(why.clone()),
                Configured::Ready => None,
            },
            _ => None,
        }
    }

    fn reporter(&self) -> Report {
        let generation = self.generation;
        let outcomes = self.outcomes.clone();
        let wake = self.wake.clone();
        Box::new(move |o| {
            outcomes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((generation, o));
            wake();
        })
    }

    /// The switch. Off or failed: a start begins, as a task, and the
    /// row reads `starting…` until its `Started` arrives; on: a stop
    /// begins, as a task, and the row reads `stopping…` until its
    /// `Stopped`. Neither is done on the loop, so a slow zellij or a
    /// long join never freezes the pane. A press while either is in
    /// flight is nothing.
    pub(super) fn toggle(&mut self, snap: &crate::cli::status::StatusSnapshot) -> Option<Notice> {
        match &self.state {
            State::On { .. } => {
                self.switch_off();
                None
            }
            State::Starting { .. } | State::Stopping { .. } => None,
            State::Off | State::Failed { .. } => self.switch_on(snap),
        }
    }

    /// Begin stopping, from On only; anything else is left as it is.
    pub(super) fn switch_off(&mut self) {
        match std::mem::replace(&mut self.state, State::Off) {
            State::On { instance } => {
                let mut report = self.reporter();
                let task = tokio::spawn(async move {
                    instance.stop().await;
                    report(Outcome::Stopped);
                });
                self.state = State::Stopping { task };
            }
            other => self.state = other,
        }
    }

    /// Begin starting, from Off or Failed only; anything else is left as
    /// it is. A notice says why it could not start at all.
    pub(super) fn switch_on(
        &mut self,
        snap: &crate::cli::status::StatusSnapshot,
    ) -> Option<Notice> {
        match std::mem::replace(&mut self.state, State::Off) {
            s @ (State::On { .. } | State::Starting { .. } | State::Stopping { .. }) => {
                self.state = s;
                None
            }
            State::Off | State::Failed { .. } => {
                // A fast, fresh refusal so the common "never set it
                // up" case answers on the keypress. It is NOT the
                // gate: the start task reads again, because the
                // config can change while zellij is being found.
                self.recheck_configured();
                if matches!(&*self.configured.borrow(), Configured::Absent) {
                    self.state = State::Off;
                    return Some(Notice {
                        title: "remote".to_string(),
                        message: UNCONFIGURED_HOW.to_string(),
                    });
                }
                self.generation += 1;
                let mut report = self.reporter();
                let (repo, home, grace) = (self.repo.clone(), self.home.clone(), self.grace);
                // Finding zellij is the task's too: it lists the session
                // synchronously, which is not the loop's to wait for
                // (codex on 369e74e).
                let panes = self.panes.clone();
                let reopen = self.reopen.clone();
                let tunnel = self.tunnel.clone();
                let bridge_wake = self.wake.clone();
                // What the TUI knows NOW, carried into the start so
                // the feed has facts before it can answer a browser:
                // the snapshot cannot be carried (it is not `Clone`),
                // and the page needs the derivation, not the source
                // (a-page-that-has-not-heard-is-not-empty).
                let seed = crate::cli::web::status_payload(&self.repo, snap, &Default::default());
                let (abort, abandoned) = tokio::sync::watch::channel(false);
                let task = tokio::spawn(async move {
                    let target_repo = repo.clone();
                    let found = tokio::task::spawn_blocking(move || {
                        Ok((panes()?, configured_target(&target_repo, &tunnel)?))
                    })
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("finding zellij panicked")));
                    let started = match found {
                        // The host choice is read fresh beside the panes.
                        Ok((panes, Some(Target::Local(provider, tunnel_grace)))) => {
                            let start = crate::cli::web::tunnel::Start {
                                provider,
                                grace: tunnel_grace,
                                abort: abandoned,
                                ask: std::sync::Arc::new(crate::cli::web::dns::Net::default()),
                            };
                            Instance::start(
                                repo,
                                home,
                                panes,
                                crate::cli::web::Startup {
                                    tunnel: Some(start),
                                    grace,
                                    seed,
                                    reopen,
                                    wake: Some(bridge_wake),
                                },
                            )
                            .await
                        }
                        Ok((panes, Some(Target::Existing(target)))) => {
                            Instance::attach(
                                repo,
                                home,
                                panes,
                                crate::cli::web::Startup {
                                    tunnel: None,
                                    grace,
                                    seed,
                                    reopen,
                                    wake: Some(bridge_wake),
                                },
                                target,
                            )
                            .await
                        }
                        Ok((_, None)) => Err(anyhow::anyhow!("{UNCONFIGURED_HOW}")),
                        Err(e) => Err(e),
                    };
                    report(match started {
                        Ok(instance) => Outcome::Started(Box::new(instance)),
                        Err(e) => Outcome::StartFailed {
                            why: format!("{e:#}"),
                        },
                    });
                });
                self.state = State::Starting { task, abort };
                None
            }
        }
    }

    /// The TUI rebuilt its snapshot; the page follows.
    /// The TUI's panes may have changed; nothing unless on.
    pub(super) fn panes_changed(&self) {
        if let State::On { instance } = &self.state {
            instance.panes_changed();
        }
    }

    pub(super) fn observe(&self, snap: &crate::cli::status::StatusSnapshot) {
        self.recheck_configured();
        if let State::On { instance } = &self.state {
            instance.observe(snap);
        }
    }

    /// Send the browser in again — through a fresh login link, so
    /// the desktop needs no ceremony; nothing unless on.
    pub(super) async fn open_again(&mut self) {
        if let Some(url) = self.link().await {
            let report = self.reporter();
            self.opener.open(&url, report);
        }
    }

    /// The default host gets a one-time login link at its proven
    /// tunnel URL (or local URL). An existing host gets its own
    /// browser URL, so its own login policy applies.
    ///
    /// ONE link, not one per destination. The row's `detail` already
    /// preferred the public URL while the browser was sent to
    /// loopback, and a second place to express the preference is
    /// exactly how the two came to disagree. The instance's URL, not
    /// the config's: a domain changed while the remote is on belongs
    /// to the next start (codex on 6f60efa).
    pub(super) async fn link(&self) -> Option<String> {
        self.minting()?.await.ok()
    }

    /// [`Self::link`] as a future that borrows nothing, while on; an
    /// owned host's failure to mint is an error, never its base URL.
    pub(super) fn minting(&self) -> Option<Minting> {
        let State::On { instance } = &self.state else {
            return None;
        };
        let base = instance
            .public_url
            .clone()
            .unwrap_or_else(|| instance.url.clone());
        if !instance.owns_host() {
            return Some(Box::pin(std::future::ready(Ok(base))));
        }
        Some(Box::pin(instance.login_link(base)))
    }

    /// Mint [`Self::link`] off the loop: `done` gets the answer from a
    /// task, and the loop is woken to take it.
    pub(super) fn mint(&self, done: super::remote_owner::Minted) {
        let Some(minting) = self.minting() else {
            done(Err(anyhow::anyhow!("the remote is not on")));
            return;
        };
        let wake = self.wake.clone();
        tokio::spawn(async move {
            done(minting.await);
            wake();
        });
    }

    pub(super) async fn admin_state(&self) -> anyhow::Result<Option<crate::cli::web::AdminState>> {
        match &self.state {
            State::On { instance } if instance.admin_available() => {
                Ok(Some(instance.admin_state().await?))
            }
            _ => Ok(None),
        }
    }

    pub(super) async fn rotate_token(&self) -> anyhow::Result<()> {
        let State::On { instance } = &self.state else {
            anyhow::bail!("the host is not running");
        };
        instance.admin_rotate().await
    }

    pub(super) async fn revoke_session(&self, id_hash: &str) -> anyhow::Result<()> {
        let State::On { instance } = &self.state else {
            anyhow::bail!("the host is not running");
        };
        instance.admin_revoke(id_hash).await
    }

    /// End the remote, everything joined: the TUI's exit path, where
    /// waiting is right. A start or stop in flight is waited for too,
    /// and a start that lands is stopped in turn.
    pub(super) async fn stop(&mut self) {
        match std::mem::replace(&mut self.state, State::Off) {
            State::On { instance } => instance.stop().await,
            State::Starting { task, abort } => {
                let _ = abort.send(true);
                let _ = task.await;
                self.stop_landed().await;
            }
            State::Stopping { task } => {
                let _ = task.await;
                self.stop_landed().await;
            }
            State::Off | State::Failed { .. } => {}
        }
    }

    /// Stop an instance a start reported while the exit was under
    /// way: nothing else will. The queue is taken before the await,
    /// not held across it.
    async fn stop_landed(&mut self) {
        let queued: Vec<(u64, Outcome)> =
            std::mem::take(&mut *self.outcomes.lock().unwrap_or_else(|e| e.into_inner()));
        for (_, outcome) in queued {
            if let Outcome::Started(instance) = outcome {
                instance.stop().await;
            }
        }
    }

    /// Absorb what the tasks and threads reported since the last
    /// turn. A start that landed is on, seeded with the loop's current
    /// snapshot and the browser sent to it; one that failed says why;
    /// a stop that finished is off. Outcomes of an earlier generation
    /// are nothing — except an instance, which is stopped, since
    /// nothing else will.
    pub(super) async fn drain(&mut self, snap: &crate::cli::status::StatusSnapshot) -> Vec<Notice> {
        let queued: Vec<(u64, Outcome)> =
            std::mem::take(&mut *self.outcomes.lock().unwrap_or_else(|e| e.into_inner()));
        let mut notices = Vec::new();
        for (generation, outcome) in queued {
            if generation != self.generation {
                if let Outcome::Started(instance) = outcome {
                    tokio::spawn(instance.stop());
                }
                continue;
            }
            match (outcome, &self.state) {
                (Outcome::Started(instance), State::Starting { .. }) => {
                    for secret in instance.known_secrets() {
                        if !self.secrets.contains(secret) {
                            self.secrets.push(secret.clone());
                        }
                    }
                    instance.observe(snap);
                    self.state = State::On { instance };
                    self.open_again().await;
                }
                (Outcome::Started(instance), _) => {
                    tokio::spawn(instance.stop());
                }
                (Outcome::StartFailed { why }, State::Starting { .. }) => {
                    self.state = State::Failed { why: why.clone() };
                    notices.push(Notice {
                        title: "remote".to_string(),
                        message: why,
                    });
                }
                (Outcome::Stopped, State::Stopping { .. }) => self.state = State::Off,
                (Outcome::BrowserFailed { why }, State::On { instance }) => {
                    notices.push(Notice {
                        title: "remote on".to_string(),
                        // The URL it actually tried, not loopback: a
                        // failure that names a different address than
                        // the one it used sends the user nowhere.
                        message: format!(
                            "{}\n\ncould not open a browser: {why}",
                            instance
                                .public_url
                                .clone()
                                .unwrap_or_else(|| instance.url.clone())
                        ),
                    });
                }
                _ => {}
            }
        }
        notices
    }
}

/// A QR of `text` as lines of half-block cells, two module rows per
/// line, a quiet zone around: light modules are the block, dark ones
/// the gap, so drawn white-on-black the code reads dark-on-light as
/// a camera expects. Empty if the text is too long to encode.
pub(super) fn qr_lines(text: &str) -> Vec<String> {
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else {
        return Vec::new();
    };
    let width = code.width();
    let colors = code.to_colors();
    const QUIET: usize = 4;
    let side = width + 2 * QUIET;
    let dark = |x: usize, y: usize| {
        (QUIET..QUIET + width).contains(&x)
            && (QUIET..QUIET + width).contains(&y)
            && colors[(y - QUIET) * width + (x - QUIET)] == qrcode::Color::Dark
    };
    (0..side)
        .step_by(2)
        .map(|y| {
            (0..side)
                .map(|x| match (dark(x, y), dark(x, y + 1)) {
                    (false, false) => '█',
                    (false, true) => '▀',
                    (true, false) => '▄',
                    (true, true) => ' ',
                })
                .collect()
        })
        .collect()
}

/// The platform opener on a thread of its own: off the loop, and with
/// nothing on the terminal — the opener may take its time or say
/// something, and the TUI's raw screen is not where either belongs.
pub(super) struct Browser;

/// How long the platform opener gets to say whether it opened.
const OPENER_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

impl Opener for Browser {
    fn open(&mut self, url: &str, mut report: Report) {
        let url = url.to_string();
        std::thread::spawn(move || {
            use crate::proc_run::{Out, RunError};
            let why = match crate::cli::html::opener() {
                Err(e) => Some(e.to_string()),
                Ok(cmd) => match crate::proc_run::run_blocking(
                    cmd.arg(&url).stderr(Out::Ring { bytes: 4096 }),
                    OPENER_BUDGET,
                ) {
                    Ok(out) if out.status.success() => None,
                    // A browser the opener started may hold its stderr
                    // for as long as it runs; the opener's own answer is
                    // its exit.
                    Err(RunError::Incomplete { status, .. }) if status.success() => None,
                    Ok(out) => {
                        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        Some(if err.is_empty() {
                            out.status.to_string()
                        } else {
                            err
                        })
                    }
                    Err(e) => Some(format!("{e}")),
                },
            };
            if let Some(why) = why {
                report(Outcome::BrowserFailed { why });
            }
        });
    }
}

#[cfg(test)]
mod tests {

    /// A first start whose connector is refused, quoting the credential
    /// it was sent: no instance ever succeeded, and neither the answer
    /// nor the published status carries that credential (codex's
    /// regression on d95c4ed).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_first_refused_attachment_never_publishes_its_credential() {
        use super::super::remote_owner::{self, Served};
        use crate::cli::config::{WebAttach, WebSection};
        use crate::cli::remote_control as rc;
        use futures_util::{SinkExt, StreamExt};
        const SECRET: &str = "SECRETFIRST";
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let hello = socket.next().await.unwrap().unwrap();
            assert!(hello.to_text().unwrap().contains(SECRET));
            let refusal =
                serde_json::json!({"type": "refused", "why": format!("rejected value {SECRET}")});
            socket
                .send(tokio_tungstenite::tungstenite::Message::Text(
                    refusal.to_string().into(),
                ))
                .await
                .unwrap();
        });
        let repo = repo_with_config();
        let mut config = crate::agent_store::load_repo_config_required(repo.path()).unwrap();
        config.web = Some(WebSection {
            port: None,
            attach: Some(WebAttach {
                endpoint: format!("ws://{addr}/connector"),
                session: "session".into(),
                credential: SECRET.into(),
                browser_url: format!("http://{addr}"),
            }),
        });
        crate::agent_store::repo_config::store(repo.path(), &config);
        let mut r = Remote::new(
            repo.path().to_path_buf(),
            None,
            Arc::new(|| {
                Ok(Arc::new(FakePanes {
                    answers: true,
                    slow: std::time::Duration::ZERO,
                }) as Arc<dyn Panes>)
            }),
            crate::cli::web::STOP_GRACE,
            Recorder::default(),
            Arc::new(|| {}),
        )
        .tunnel_from(Arc::new(|| Ok(None)));
        crate::cli::monitor::ensure_runtime_dir().unwrap();
        let mut served = Served::starting(repo.path());
        served.armed(None, &r);
        let id = "first-failure";
        rc::write_atomic(
            &rc::request_path(repo.path(), id),
            &rc::Request {
                id: id.into(),
                ask: rc::Want::On.into(),
                owner: remote_owner::me().unwrap(),
            },
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(id.to_string()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut notices = Vec::new();
        let response = loop {
            notices.extend(remote_owner::pump(&mut served, &mut r, &rx, &snap()).await);
            if let Some(response) = rc::read::<rc::Response>(&rc::result_path(repo.path(), id)) {
                break response;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no failed-start result"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        server.await.unwrap();
        let answered = serde_json::to_string(&response).unwrap();
        assert!(
            matches!(&response.outcome, rc::Outcome::Failed { reason } if reason.contains("rejected value")),
            "{answered}"
        );
        assert!(!answered.contains(SECRET), "{answered}");
        let published = std::fs::read_to_string(rc::status_path(repo.path())).unwrap();
        assert!(published.contains("\"failed\""), "{published}");
        assert!(!published.contains(SECRET), "{published}");
        assert!(
            notices.iter().all(|n| !n.message.contains(SECRET)),
            "nor the operator's notice: {notices:?}"
        );
        r.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_existing_host_uses_its_login_and_keeps_its_own_lifetime() {
        use crate::cli::config::{WebAttach, WebSection};

        let repo = repo_with_config();
        let home = repo.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let host = clank_web_cloudflare::host::Host::start(
            0,
            "existing-session".into(),
            Some(home.clone()),
            crate::cli::team::check_user_config,
        )
        .await
        .unwrap();
        let browser_url = host.local_url.clone();
        let mut config = crate::agent_store::load_repo_config_required(repo.path()).unwrap();
        config.web = Some(WebSection {
            port: None,
            attach: Some(WebAttach {
                endpoint: host.connector_url.clone(),
                session: "existing-session".into(),
                credential: host.credential.clone(),
                browser_url: browser_url.clone(),
            }),
        });
        crate::agent_store::repo_config::store(repo.path(), &config);
        let rec = Recorder::default();
        let mut remote = Remote::new(
            repo.path().to_path_buf(),
            Some(home.clone()),
            Arc::new(|| {
                Ok(Arc::new(FakePanes {
                    answers: true,
                    slow: std::time::Duration::ZERO,
                }) as Arc<dyn Panes>)
            }),
            crate::cli::web::STOP_GRACE,
            rec.clone(),
            Arc::new(|| {}),
        )
        .tunnel_from(Arc::new(|| {
            panic!("an existing host needs no local tunnel")
        }));
        assert_eq!(remote.shown(), Shown::Off);
        assert!(remote.admin_state().await.unwrap().is_none());
        let snap = snap();
        remote.toggle(&snap);
        assert!(settle(&mut remote, &snap).await.is_empty());
        assert_eq!(remote.shown(), Shown::On);
        assert_eq!(remote.link().await.as_deref(), Some(browser_url.as_str()));
        assert_eq!(
            rec.opened.lock().unwrap().as_slice(),
            std::slice::from_ref(&browser_url)
        );
        assert!(remote.admin_state().await.unwrap().is_none());
        assert_eq!(
            crate::cli::status_tui::input::remote_actions_for(
                true,
                remote.admin_state().await.unwrap().is_some(),
            ),
            vec![
                crate::cli::status_tui::input::RemoteAction::Switch,
                crate::cli::status_tui::input::RemoteAction::Open,
                crate::cli::status_tui::input::RemoteAction::Phone,
            ]
        );
        remote.stop().await;
        assert!(
            reqwest::get(format!("{browser_url}/instance"))
                .await
                .unwrap()
                .status()
                .is_success()
        );
        host.stop().await;
    }

    #[tokio::test]
    async fn an_unreadable_repo_config_hides_admin_controls() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join(".clank")).unwrap();
        std::fs::write(repo.path().join(".clank/config.json"), "not json").unwrap();
        let remote = Remote::new(
            repo.path().to_path_buf(),
            None,
            Arc::new(|| panic!("no panes requested")),
            crate::cli::web::STOP_GRACE,
            Recorder::default(),
            Arc::new(|| {}),
        )
        .tunnel_from(Arc::new(|| Ok(None)));
        assert_eq!(remote.shown(), Shown::Failed);
        assert!(remote.admin_state().await.unwrap().is_none());
    }

    /// The browser is sent where the row says. ONE link, so the two
    /// cannot drift: the bug was a `detail` that preferred the tunnel
    /// while the opener preferred loopback.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_browser_is_opened_at_the_url_the_row_shows() {
        let repo = repo_with_config();
        let (mut r, rec) = remote(repo.path(), true);
        let snap = snap();
        r.toggle(&snap);
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::On);

        let shown = r.detail().expect("on, so the row shows a URL");
        let link = r.link().await.expect("on, so there is a link");
        assert!(
            link.starts_with(&format!("{shown}/login?t=")),
            "the link is built on the URL the row shows: {link} vs {shown}"
        );

        let opened = rec.opened.lock().unwrap().clone();
        assert_eq!(opened.len(), 1, "opened once on coming on");
        assert!(
            opened[0].starts_with(&format!("{shown}/login?t=")),
            "the browser was sent to the row's URL: {:?} vs {shown}",
            opened[0]
        );
        r.stop().await;
    }
    use super::*;
    use crate::cli::open_zellij::{PaneMeta, SubscribeChild};

    /// Two module rows per line, a four-module quiet zone of light
    /// cells, and the finder pattern where every QR has one: the
    /// first module row is seven dark, the second dark-light-dark.
    #[test]
    fn a_qr_is_half_block_lines_with_a_quiet_zone() {
        let lines = qr_lines("http://localhost:1234/register?t=abc");
        let side = lines[0].chars().count();
        assert!(side >= 21 + 8);
        assert_eq!(lines.len(), side.div_ceil(2));
        assert!(
            lines[0].chars().all(|c| c == '█'),
            "quiet zone: {}",
            lines[0]
        );
        let third: Vec<char> = lines[2].chars().collect();
        assert_eq!(&third[..4], ['█'; 4], "{}", lines[2]);
        assert_eq!(third[4], ' ', "dark over dark: {}", lines[2]);
        assert_eq!(third[5], '▄', "dark over light: {}", lines[2]);
        assert_eq!(third[10], ' ', "{}", lines[2]);
        assert_eq!(third[11], '█', "{}", lines[2]);
        assert!(qr_lines(&"x".repeat(5000)).is_empty(), "too long to encode");
    }

    /// A zellij with no agent panes and nothing to subscribe to, or
    /// one that does not answer.
    struct FakePanes {
        answers: bool,
        /// A listing that takes its time, as zellij under load does.
        slow: std::time::Duration,
    }

    impl Panes for FakePanes {
        fn session(&self) -> &str {
            "s"
        }
        fn table(&self) -> Option<Vec<PaneMeta>> {
            std::thread::sleep(self.slow);
            self.answers.then(Vec::new)
        }
        fn subscribe(&self, _ids: &[String]) -> Option<SubscribeChild> {
            None
        }
        fn say(&self, _pane: &str, _text: &str) -> Result<(), crate::cli::open_zellij::PaneWrite> {
            Ok(())
        }
        fn stop(&self, _pane: &str) -> Result<(), crate::cli::open_zellij::PaneWrite> {
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct Recorder {
        opened: Arc<Mutex<Vec<String>>>,
        reports: Arc<Mutex<Vec<Report>>>,
    }

    impl Opener for Recorder {
        fn open(&mut self, url: &str, report: Report) {
            self.opened.lock().unwrap().push(url.to_string());
            self.reports.lock().unwrap().push(report);
        }
    }

    fn repo_with_config() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        crate::agent_store::repo_config::store(
            dir.path(),
            &crate::cli::teams_config::RepoConfigFile::default(),
        );
        dir
    }

    fn remote(repo: &std::path::Path, answers: bool) -> (Remote<Recorder>, Recorder) {
        remote_with(
            repo,
            answers,
            std::time::Duration::ZERO,
            crate::cli::web::STOP_GRACE,
        )
    }

    /// `slow` is both how long finding zellij takes and how long each
    /// listing does.
    /// A remote with a tunnel that forwards to the instance's own
    /// loopback URL. Every remote has one now — a remote with no
    /// tunnel refuses to start at all — so the lifecycle tests carry
    /// the smallest tunnel that is still a tunnel.
    fn remote_with(
        repo: &std::path::Path,
        answers: bool,
        slow: std::time::Duration,
        grace: std::time::Duration,
    ) -> (Remote<Recorder>, Recorder) {
        remote_waking(repo, answers, slow, grace, Arc::new(|| {}))
    }

    fn remote_waking(
        repo: &std::path::Path,
        answers: bool,
        slow: std::time::Duration,
        grace: std::time::Duration,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> (Remote<Recorder>, Recorder) {
        // A tunnel needs a home for its lease, and this fake one
        // needs the port before the instance binds it, so the port
        // is settled up front — but ONLY when zellij will answer,
        // because a start that fails before listening must leave the
        // repo with no port remembered.
        let home = repo.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let port = if answers {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let p = l.local_addr().unwrap().port();
            drop(l);
            crate::agent_store::record_web_port(repo, p).unwrap();
            p
        } else {
            0
        };
        let rec = Recorder::default();
        let provider = Arc::new(FakeTunnel {
            allocated: false,
            // The loopback LITERAL, while the instance reports itself
            // as `localhost`. Both reach the same server, so the probe
            // passes, but they differ as strings — which is the only
            // way a test can tell the public URL from the local one.
            url: format!("http://127.0.0.1:{port}"),
            pending: false,
            started: Default::default(),
            stopped: Default::default(),
        });
        let r = Remote::new(
            repo.to_path_buf(),
            Some(home.clone()),
            Arc::new(move || {
                std::thread::sleep(slow);
                Ok(Arc::new(FakePanes { answers, slow }) as Arc<dyn Panes>)
            }),
            grace,
            rec.clone(),
            wake,
        )
        .tunnel_from(Arc::new(move || {
            Ok(Some((
                provider.clone() as Arc<dyn crate::cli::web::tunnel::Provider>,
                std::time::Duration::from_secs(5),
            )))
        }));
        (r, rec)
    }

    /// The display cache is not the gate. A source that said Some
    /// when the row was painted and says None by the time the start
    /// task reads it must NOT bind a loopback-only server: the
    /// fresh read in the task decides (codex on 5149876).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tunnel_removed_after_the_row_was_painted_still_refuses() {
        let repo = repo_with_config();
        let home = repo.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counting = reads.clone();
        let rec = Recorder::default();
        let mut r = Remote::new(
            repo.path().to_path_buf(),
            Some(home),
            Arc::new(|| {
                Ok(Arc::new(FakePanes {
                    answers: true,
                    slow: std::time::Duration::ZERO,
                }) as Arc<dyn Panes>)
            }),
            crate::cli::web::STOP_GRACE,
            rec.clone(),
            Arc::new(|| {}),
        )
        .tunnel_from(Arc::new(move || {
            // Configured for the first two reads — the one that fills
            // the row's cache and the one the toggle makes — and gone
            // by the time the start task looks.
            if counting.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
                Ok(Some((
                    Arc::new(FakeTunnel {
                        allocated: false,
                        url: "http://localhost:1".to_string(),
                        pending: false,
                        started: Default::default(),
                        stopped: Default::default(),
                    }) as Arc<dyn crate::cli::web::tunnel::Provider>,
                    std::time::Duration::from_secs(1),
                )))
            } else {
                Ok(None)
            }
        }));
        assert_eq!(r.shown(), Shown::Off, "the row saw a configured tunnel");

        let snap = snap();
        assert_eq!(r.toggle(&snap), None, "the keypress had a tunnel to start");
        let notices = settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::Failed, "the fresh read refused it");
        let why = r.detail().unwrap();
        assert!(why.contains("No remote is configured"), "{why}");
        assert!(!notices.is_empty());
        assert!(rec.opened.lock().unwrap().is_empty(), "no browser");
        assert_eq!(
            crate::agent_store::web_port(repo.path()).unwrap(),
            None,
            "and nothing was bound"
        );
        r.stop().await;
    }

    /// A tunnel that IS configured but cannot be built — a retired
    /// provider, a config that will not parse — is an error to show,
    /// not an absence to misreport (codex on 5149876).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_source_that_errors_is_not_the_same_as_no_tunnel() {
        let repo = repo_with_config();
        let rec = Recorder::default();
        let mut r = Remote::new(
            repo.path().to_path_buf(),
            Some(repo.path().to_path_buf()),
            Arc::new(|| {
                Ok(Arc::new(FakePanes {
                    answers: true,
                    slow: std::time::Duration::ZERO,
                }) as Arc<dyn Panes>)
            }),
            crate::cli::web::STOP_GRACE,
            rec.clone(),
            Arc::new(|| {}),
        )
        .tunnel_from(Arc::new(|| {
            anyhow::bail!("the `ngrok` provider is gone: use `quick`")
        }));

        assert_eq!(r.shown(), Shown::Failed, "not `unconfigured`");
        let why = r.detail().unwrap();
        assert!(why.contains("is gone"), "the reason is shown: {why}");
        assert!(
            !why.contains("not configured") && !why.contains("No remote is configured"),
            "a broken tunnel is not an absent one: {why}"
        );

        // And throwing the switch reports the same reason rather
        // than telling the operator to add a tunnel they have.
        let snap = snap();
        assert_eq!(r.toggle(&snap), None, "it is not refused as absent");
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::Failed);
        let why = r.detail().unwrap();
        assert!(why.contains("is gone"), "{why}");
        r.stop().await;
    }

    /// The switch refuses when no tunnel is configured, and says the
    /// config line to add: a page on loopback reaches nobody, which
    /// is the whole point of the remote.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unconfigured_remote_refuses_and_binds_nothing() {
        let repo = repo_with_config();
        let (mut r, rec) = {
            let rec = Recorder::default();
            let r = Remote::new(
                repo.path().to_path_buf(),
                None,
                Arc::new(|| {
                    Ok(Arc::new(FakePanes {
                        answers: true,
                        slow: std::time::Duration::ZERO,
                    }) as Arc<dyn Panes>)
                }),
                crate::cli::web::STOP_GRACE,
                rec.clone(),
                Arc::new(|| {}),
            )
            .tunnel_from(Arc::new(|| Ok(None)));
            (r, rec)
        };
        assert_eq!(r.shown(), Shown::Unconfigured);
        assert_eq!(r.detail().as_deref(), Some("not configured"));

        let notice = r.toggle(&snap()).expect("the switch says why");
        assert!(notice.message.contains("remote.tunnel") || notice.message.contains("\"tunnel\""));
        assert!(notice.message.contains("quick"), "{}", notice.message);
        assert_eq!(r.shown(), Shown::Unconfigured, "and nothing started");
        assert!(rec.opened.lock().unwrap().is_empty(), "no browser");
        // Nothing was bound: the repo never had to remember a port.
        assert_eq!(crate::agent_store::web_port(repo.path()).unwrap(), None);
        r.stop().await;
    }

    /// The desired-state primitives a `clank remote` request uses: on
    /// while on, and off while off, change nothing; the transitions go
    /// through the same tasks as the keyboard's toggle.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn switching_to_the_state_it_is_in_does_nothing() {
        use std::time::Duration;
        let repo = repo_with_config();
        let (mut r, _) = remote_with(
            repo.path(),
            true,
            Duration::from_millis(10),
            Duration::from_millis(150),
        );
        let snap = snap();
        r.switch_off();
        assert_eq!(r.shown(), Shown::Off, "off while off");
        assert!(r.switch_on(&snap).is_none());
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::On);
        let generation = r.generation;
        assert!(r.switch_on(&snap).is_none());
        assert_eq!(
            (r.shown(), r.generation),
            (Shown::On, generation),
            "on while on: no restart"
        );
        r.switch_off();
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::Off);
        r.stop().await;
    }

    /// The next listing is held until the driver releases it. Startup listings
    /// remain immediate; readiness is the actual call entering, not a delay.
    type ListingGate = (
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    );

    struct HeldListing {
        next: Mutex<Option<ListingGate>>,
        finished: std::sync::atomic::AtomicBool,
    }

    impl Panes for HeldListing {
        fn session(&self) -> &str {
            "s"
        }
        fn table(&self) -> Option<Vec<PaneMeta>> {
            let next = self.next.lock().unwrap().take();
            if let Some((entered, held)) = next {
                let _ = entered.send(());
                // Disconnecting releases this on test failure as well.
                let _ = held.recv_timeout(std::time::Duration::from_secs(10));
                self.finished
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            Some(Vec::new())
        }
        fn subscribe(&self, _: &[String]) -> Option<SubscribeChild> {
            None
        }
        fn say(&self, _: &str, _: &str) -> Result<(), crate::cli::open_zellij::PaneWrite> {
            Ok(())
        }
        fn stop(&self, _: &str) -> Result<(), crate::cli::open_zellij::PaneWrite> {
            Ok(())
        }
    }

    async fn off_during_listing(grace: std::time::Duration) {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        let repo = repo_with_config();
        let (mut r, _) = remote_with(repo.path(), true, Duration::ZERO, grace);
        let panes = Arc::new(HeldListing {
            next: Mutex::new(None),
            finished: AtomicBool::new(false),
        });
        r.panes = Arc::new({
            let panes = panes.clone();
            move || Ok(panes.clone() as Arc<dyn Panes>)
        });
        let snap = snap();
        r.toggle(&snap);
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::On);
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        *panes.next.lock().unwrap() = Some((entered, held));
        r.panes_changed();
        tokio::time::timeout(Duration::from_secs(10), started)
            .await
            .unwrap()
            .unwrap();
        r.toggle(&snap);
        assert_eq!(r.shown(), Shown::Stopping);
        let mut stopped = Box::pin(r.stop());
        assert!(futures_util::poll!(stopped.as_mut()).is_pending());
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), stopped)
            .await
            .unwrap();
        assert!(
            panes.finished.load(Ordering::SeqCst),
            "off left the listing running"
        );
        assert_eq!(r.shown(), Shown::Off);
    }

    /// Zero grace forces shutdown to join blocking work even when async tasks
    /// get no grace period. Blocking's cancellation test holds that join itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn off_waits_for_a_listing_past_the_grace() {
        off_during_listing(std::time::Duration::ZERO).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn off_joins_a_listing_in_flight() {
        off_during_listing(crate::cli::web::STOP_GRACE).await;
    }

    /// Past the grace, off aborts AND joins the remote's async tasks: the
    /// supervisor stuck on a listing is gone while the listing still runs,
    /// and once off returns no task of the remote's is alive.
    ///
    /// One worker thread, because tokio wakes a task's joiner before it
    /// drops the task from the live count; on a second worker the count
    /// could lag the join it is meant to observe.
    #[tokio::test(flavor = "current_thread")]
    async fn off_joins_every_async_task_not_only_the_listing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        let metrics = tokio::runtime::Handle::current().metrics();
        let baseline = metrics.num_alive_tasks();
        let repo = repo_with_config();
        let (mut r, _) = remote_with(repo.path(), true, Duration::ZERO, Duration::ZERO);
        let panes = Arc::new(HeldListing {
            next: Mutex::new(None),
            finished: AtomicBool::new(false),
        });
        r.panes = Arc::new({
            let panes = panes.clone();
            move || Ok(panes.clone() as Arc<dyn Panes>)
        });
        let snap = snap();
        r.toggle(&snap);
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::On);
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        *panes.next.lock().unwrap() = Some((entered, held));
        r.panes_changed();
        tokio::time::timeout(Duration::from_secs(10), started)
            .await
            .unwrap()
            .unwrap();
        r.toggle(&snap);
        assert_eq!(r.shown(), Shown::Stopping);
        let only_the_stop_task = baseline + 1;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while metrics.num_alive_tasks() != only_the_stop_task
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            metrics.num_alive_tasks(),
            only_the_stop_task,
            "the supervisor waiting on the listing was not aborted and joined"
        );
        assert!(!panes.finished.load(Ordering::SeqCst));
        let mut stopped = Box::pin(r.stop());
        assert!(futures_util::poll!(stopped.as_mut()).is_pending());
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), stopped)
            .await
            .unwrap();
        assert!(panes.finished.load(Ordering::SeqCst));
        assert_eq!(r.shown(), Shown::Off);
        assert_eq!(
            metrics.num_alive_tasks(),
            baseline,
            "off left a task of the remote's alive"
        );
    }

    /// A provider whose "tunnel" is the loopback itself: its URL is
    /// wherever the test points it, and it records whether it was
    /// started and stopped. A `pending` one never finishes starting.
    struct FakeTunnel {
        url: String,
        /// True when the hostname is only known at start — the kind
        /// leased after discovery rather than claimed before.
        allocated: bool,
        pending: bool,
        started: Arc<std::sync::atomic::AtomicBool>,
        stopped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl crate::cli::web::tunnel::Provider for FakeTunnel {
        fn reservation(&self) -> Option<String> {
            self.allocated
                .then_some(())
                .map_or(Some(self.url.clone()), |_| None)
        }
        fn start(
            &self,
            _port: u16,
            _deadline: tokio::time::Instant,
        ) -> futures_util::future::BoxFuture<
            '_,
            anyhow::Result<(String, Box<dyn crate::cli::web::tunnel::Handle>)>,
        > {
            self.started
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let stopped = self.stopped.clone();
            let pending = self.pending;
            let url = self.url.clone();
            Box::pin(async move {
                if pending {
                    std::future::pending::<()>().await;
                }
                Ok((
                    url,
                    Box::new(FakeHandle { stopped }) as Box<dyn crate::cli::web::tunnel::Handle>,
                ))
            })
        }
    }

    struct FakeHandle {
        stopped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl crate::cli::web::tunnel::Handle for FakeHandle {
        fn stop(self: Box<Self>) -> futures_util::future::BoxFuture<'static, Option<String>> {
            self.stopped
                .store(true, std::sync::atomic::Ordering::Relaxed);
            Box::pin(async { None })
        }
    }

    /// A remote with a tunnel provider, on a port decided now so the
    /// provider's fixed URL can name it — its own, unless `url` says
    /// otherwise — with a one-second grace.
    async fn tunnelled(
        home: &std::path::Path,
        url: Option<String>,
        pending: bool,
    ) -> (Remote<Recorder>, tempfile::TempDir, Arc<FakeTunnel>) {
        tunnelled_with(home, url, pending, false).await
    }

    async fn tunnelled_with(
        home: &std::path::Path,
        url: Option<String>,
        pending: bool,
        allocated: bool,
    ) -> (Remote<Recorder>, tempfile::TempDir, Arc<FakeTunnel>) {
        let repo = repo_with_config();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        crate::agent_store::record_web_port(repo.path(), port).unwrap();
        let provider = Arc::new(FakeTunnel {
            allocated,
            // The literal it actually binds, not a name: an
            // allocated endpoint is resolved at its own nameservers
            // now, and `localhost` has no zone to ask.
            url: url.unwrap_or_else(|| format!("http://127.0.0.1:{port}")),
            pending,
            started: Default::default(),
            stopped: Default::default(),
        });
        let source = provider.clone();
        let r = Remote::new(
            repo.path().to_path_buf(),
            Some(home.to_path_buf()),
            Arc::new(|| {
                Ok(Arc::new(FakePanes {
                    answers: true,
                    slow: std::time::Duration::ZERO,
                }) as Arc<dyn Panes>)
            }),
            crate::cli::web::STOP_GRACE,
            Recorder::default(),
            Arc::new(|| {}),
        )
        .tunnel_from(Arc::new(move || {
            Ok(Some((
                source.clone() as Arc<dyn crate::cli::web::tunnel::Provider>,
                std::time::Duration::from_secs(1),
            )))
        }));
        (r, repo, provider)
    }

    /// Who signs a browser back in after a start made a new token.
    enum SignIn {
        /// This remote's own server, through its login page.
        Here,
        /// Another door on the same home, as another repo's remote is.
        Elsewhere,
    }

    /// A start that had to make a new token over sessions an earlier
    /// one opened — a former keychain install's first — says so on the
    /// row and in the owner's status, naming the way back in; and once
    /// a browser signs in, through this remote or another door on the
    /// same home, both stop saying it without a restart.
    async fn signed_out_until_a_sign_in(how: SignIn) {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".clank")).unwrap();
        let now = crate::age::now_rfc3339();
        std::fs::write(
            clank_web_cloudflare::door::sessions_path(home.path()),
            serde_json::json!({"sessions": [{
                "id_hash": "00".repeat(32),
                "how": "token",
                "created": now,
                "last_seen": now,
            }]})
            .to_string(),
        )
        .unwrap();
        let snap = snap();
        let (mut r, repo, tunnel) = tunnelled(home.path(), None, false).await;
        assert_eq!(r.toggle(&snap), None);
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::On);
        let detail = r.detail().unwrap();
        assert!(
            detail.starts_with(&tunnel.url) && detail.contains("clank remote link"),
            "{detail}"
        );
        let told = super::super::remote_owner::Switch::notice(&r).unwrap();
        assert!(told.contains("1 signed-in browser was"), "{told}");
        let mut served = super::super::remote_owner::Served::starting(repo.path());
        let published = |served: &mut super::super::remote_owner::Served, r: &Remote<Recorder>| {
            served.publish(r);
            crate::cli::remote_control::read::<crate::cli::remote_control::Status>(
                &crate::cli::remote_control::status_path(repo.path()),
            )
            .unwrap()
            .notice
        };
        assert_eq!(published(&mut served, &r).as_deref(), Some(told.as_str()));

        let door = clank_web_cloudflare::door::Door::new(
            Some(home.path().to_path_buf()),
            crate::cli::team::check_user_config,
        );
        let token = door.token().unwrap();
        match how {
            SignIn::Here => {
                let base = r.base_url().unwrap();
                let answer = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .unwrap()
                    .post(format!("{base}/login"))
                    .header("origin", &base)
                    .json(&serde_json::json!({"token": token}))
                    .send()
                    .await
                    .unwrap();
                assert!(answer.status().is_success(), "{}", answer.status());
            }
            SignIn::Elsewhere => {
                assert!(door.open_session_for_token(&token).unwrap().is_some());
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while super::super::remote_owner::Switch::notice(&r).is_some()
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(super::super::remote_owner::Switch::notice(&r), None);
        assert_eq!(r.detail().as_deref(), Some(tunnel.url.as_str()));
        assert_eq!(published(&mut served, &r), None);
        r.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_sign_in_here_ends_the_reconnect_notice() {
        signed_out_until_a_sign_in(SignIn::Here).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_sign_in_through_another_door_ends_the_reconnect_notice() {
        signed_out_until_a_sign_in(SignIn::Elsewhere).await;
    }

    /// With a provider configured, on means the tunnel is leased,
    /// started and proven — the row shows the public URL — and off
    /// ends it and releases the endpoint. A second remote on the
    /// same endpoint is refused naming the holder and starts no
    /// tunnel; one whose URL is not proven is refused and the tunnel
    /// that was started is stopped. (Another remote's nonce is the
    /// probe's own test: an IP is no relying party.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tunnel_is_leased_proven_and_ends_with_the_remote() {
        use std::sync::atomic::Ordering::Relaxed;
        let home = tempfile::tempdir().unwrap();
        let snap = snap();
        let (mut a, _repo_a, tunnel_a) = tunnelled(home.path(), None, false).await;
        assert_eq!(a.toggle(&snap), None);
        settle(&mut a, &snap).await;
        assert_eq!(a.shown(), Shown::On);
        assert_eq!(
            a.detail().as_deref(),
            Some(tunnel_a.url.as_str()),
            "the public URL"
        );
        assert!(tunnel_a.started.load(Relaxed) && !tunnel_a.stopped.load(Relaxed));

        // The same endpoint, claimed by another remote.
        let (mut b, _repo_b, tunnel_b) =
            tunnelled(home.path(), Some(tunnel_a.url.clone()), false).await;
        assert_eq!(b.toggle(&snap), None);
        let notices = settle(&mut b, &snap).await;
        assert_eq!(b.shown(), Shown::Failed);
        let why = b.detail().unwrap();
        assert!(why.contains("held by"), "{why}");
        assert!(!notices.is_empty());
        assert!(
            !tunnel_b.started.load(Relaxed),
            "refused before anything started"
        );

        assert_eq!(a.toggle(&snap), None);
        settle(&mut a, &snap).await;
        assert_eq!(a.shown(), Shown::Off);
        assert!(
            tunnel_a.stopped.load(Relaxed),
            "the tunnel ends with the remote"
        );

        // Released: b's start is refused by the probe now, not the
        // lease — nothing answers at a's old URL.
        assert_eq!(b.toggle(&snap), None);
        settle(&mut b, &snap).await;
        assert_eq!(b.shown(), Shown::Failed);
        let why = b.detail().unwrap();
        assert!(why.contains("not reachable"), "{why}");
        assert!(
            tunnel_b.started.load(Relaxed) && tunnel_b.stopped.load(Relaxed),
            "the tunnel that was started is stopped"
        );
        b.stop().await;
    }

    /// An ALLOCATED endpoint — a hostname that does not exist until
    /// the tunnel is handed one — is leased after the start reports
    /// it, and a second remote on the same allocated name is refused
    /// by that lease. A CLAIMED endpoint whose tunnel comes up
    /// somewhere else is an error, not a hostname to adopt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_allocated_endpoint_is_leased_once_the_start_names_it() {
        use std::sync::atomic::Ordering::Relaxed;
        let home = tempfile::tempdir().unwrap();
        let snap = snap();

        // Allocated: reservation() is None, so nothing is leased
        // before the start; the URL it reports is leased after.
        let (mut a, _repo_a, tunnel_a) = tunnelled_with(home.path(), None, false, true).await;
        assert!(
            crate::cli::web::tunnel::Provider::reservation(&*tunnel_a).is_none(),
            "nothing to claim up front"
        );
        assert_eq!(a.toggle(&snap), None);
        settle(&mut a, &snap).await;
        assert_eq!(a.shown(), Shown::On);
        assert_eq!(a.detail().as_deref(), Some(tunnel_a.url.as_str()));
        assert!(tunnel_a.started.load(Relaxed));

        // A second remote handed the SAME allocated name: the lease
        // taken after discovery still excludes it, and its tunnel is
        // stopped rather than left running.
        let (mut b, _repo_b, tunnel_b) =
            tunnelled_with(home.path(), Some(tunnel_a.url.clone()), false, true).await;
        assert_eq!(b.toggle(&snap), None);
        settle(&mut b, &snap).await;
        assert_eq!(b.shown(), Shown::Failed);
        let why = b.detail().unwrap();
        assert!(why.contains("held by"), "{why}");
        assert!(
            tunnel_b.started.load(Relaxed) && tunnel_b.stopped.load(Relaxed),
            "started to learn the name, then stopped"
        );
        a.stop().await;
        b.stop().await;
    }

    /// A claimed reservation the tunnel contradicts is refused, and
    /// what it did start is torn down.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reservation_the_tunnel_contradicts_is_an_error() {
        use std::sync::atomic::Ordering::Relaxed;
        let home = tempfile::tempdir().unwrap();
        let repo = repo_with_config();
        let rec = Recorder::default();
        // Claims one hostname, comes up on another.
        let provider = Arc::new(FakeTunnel {
            allocated: false,
            url: "http://localhost:9".to_string(),
            pending: false,
            started: Default::default(),
            stopped: Default::default(),
        });
        let claimed = Arc::new(Claiming {
            claim: "http://elsewhere.example:1".to_string(),
            inner: provider.clone(),
        });
        let mut r = Remote::new(
            repo.path().to_path_buf(),
            Some(home.path().to_path_buf()),
            Arc::new(|| {
                Ok(Arc::new(FakePanes {
                    answers: true,
                    slow: std::time::Duration::ZERO,
                }) as Arc<dyn Panes>)
            }),
            crate::cli::web::STOP_GRACE,
            rec.clone(),
            Arc::new(|| {}),
        )
        .tunnel_from(Arc::new(move || {
            Ok(Some((
                claimed.clone() as Arc<dyn crate::cli::web::tunnel::Provider>,
                std::time::Duration::from_secs(2),
            )))
        }));
        let snap = snap();
        assert_eq!(r.toggle(&snap), None);
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::Failed);
        let why = r.detail().unwrap();
        assert!(
            why.contains("reserved") && why.contains("came up on"),
            "{why}"
        );
        assert!(provider.stopped.load(Relaxed), "what started is stopped");
        r.stop().await;
    }

    /// Wraps a provider to claim a DIFFERENT endpoint than the one
    /// its start will report.
    struct Claiming {
        claim: String,
        inner: Arc<FakeTunnel>,
    }

    impl crate::cli::web::tunnel::Provider for Claiming {
        fn reservation(&self) -> Option<String> {
            Some(self.claim.clone())
        }
        fn start(
            &self,
            port: u16,
            deadline: tokio::time::Instant,
        ) -> futures_util::future::BoxFuture<
            '_,
            anyhow::Result<(String, Box<dyn crate::cli::web::tunnel::Handle>)>,
        > {
            self.inner.start(port, deadline)
        }
    }

    /// A provider that never finishes connecting: the start fails at
    /// the grace, and the exit path abandons it at once rather than
    /// waiting the grace out (codex on 6f60efa).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pending_tunnel_is_abandoned_by_the_grace_and_by_quitting() {
        let home = tempfile::tempdir().unwrap();
        let snap = snap();
        let (mut p, _repo_p, _tunnel_p) = tunnelled(home.path(), None, true).await;
        assert_eq!(p.toggle(&snap), None);
        let started = std::time::Instant::now();
        settle(&mut p, &snap).await;
        assert_eq!(p.shown(), Shown::Failed);
        let why = p.detail().unwrap();
        assert!(why.contains("did not come up within 1s"), "{why}");
        // A provider that ignores its deadline is cut off by the
        // caller's backstop, one stop-bound later. Still bounded,
        // just not by the grace alone.
        assert!(
            started.elapsed()
                < std::time::Duration::from_secs(1)
                    + crate::cli::web::tunnel::STOP_BOUND
                    + std::time::Duration::from_secs(3),
            "bounded by the grace and the backstop: {:?}",
            started.elapsed()
        );
        p.stop().await;

        let (mut q, _repo_q, _tunnel_q) = tunnelled(home.path(), None, true).await;
        assert_eq!(q.toggle(&snap), None);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(q.shown(), Shown::Starting);
        let quitting = std::time::Instant::now();
        q.stop().await;
        assert!(
            quitting.elapsed() < std::time::Duration::from_millis(800),
            "quitting does not wait out the connect: {:?}",
            quitting.elapsed()
        );
        assert_eq!(q.shown(), Shown::Off);
    }

    fn port_of(url: &str) -> u16 {
        url.rsplit(':').next().unwrap().parse().unwrap()
    }

    /// Wait for the switch to leave a transient state: the loop's
    /// drain, as the wake would drive it.
    async fn settle(
        r: &mut Remote<Recorder>,
        snap: &crate::cli::status::StatusSnapshot,
    ) -> Vec<Notice> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let notices = r.drain(snap).await;
            if !matches!(r.shown(), Shown::Starting | Shown::Stopping)
                || std::time::Instant::now() > deadline
            {
                return notices;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    fn snap() -> crate::cli::status::StatusSnapshot {
        crate::cli::status_tui::fixtures::snap(None, vec![])
    }

    /// The press returns at once and the row reads `starting…` while
    /// a slow zellij is listed off the loop; started, the page answers
    /// on the repo's port, seeded with the loop's snapshot, and the
    /// browser is sent there once. Off is a task too: `stopping…`,
    /// then nothing answers and every task is joined — an open
    /// `/events` stream is ended, not left. On again binds the same
    /// port. The TUI's `stop` ends it all the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn on_and_off_are_tasks_and_off_joins_everything() {
        use std::time::Duration;
        let repo = repo_with_config();
        let (mut r, rec) = remote_with(
            repo.path(),
            true,
            Duration::from_millis(300),
            crate::cli::web::STOP_GRACE,
        );
        let snap = snap();
        assert!(!r.hosting(), "nothing a restart would cut");
        let pressed = std::time::Instant::now();
        assert_eq!(r.toggle(&snap), None);
        assert!(
            pressed.elapsed() < Duration::from_millis(100),
            "not on the loop"
        );
        assert_eq!(r.shown(), Shown::Starting);
        assert!(r.hosting(), "a remote coming up is already hosted");
        assert!(settle(&mut r, &snap).await.is_empty());
        assert_eq!(r.shown(), Shown::On);
        assert!(r.hosting());
        let url = r.detail().unwrap();
        let port = port_of(&url);
        assert_eq!(
            crate::agent_store::web_port(repo.path()).unwrap(),
            Some(port)
        );
        // The browser is sent in through a login link: the page
        // itself asks for a session first.
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let opened = rec.opened.lock().unwrap().clone();
        assert_eq!(opened.len(), 1);
        assert!(
            opened[0].starts_with(&format!("{url}/login?t=")),
            "{opened:?}"
        );
        let welcome = client.get(&opened[0]).send().await.unwrap();
        assert_eq!(welcome.status(), 303);
        let cookie = welcome
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let page = client
            .get(&url)
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(page.status(), 200);
        assert!(page.text().await.unwrap().contains("<title>clank</title>"));
        // Seeded: the socket opens with the snapshot's facts, before
        // any repository change. It is a WebSocket now, and it
        // carries the page's origin like any other request from it.
        let mut opening = String::new();
        let mut socket = {
            use futures_util::StreamExt;
            let request = tokio_tungstenite::tungstenite::handshake::client::Request::builder()
                .uri(format!("{}/events", url.replacen("http://", "ws://", 1)))
                .header("host", url.replacen("http://", "", 1))
                .header("origin", &url)
                .header("cookie", &cookie)
                .header("connection", "Upgrade")
                .header("upgrade", "websocket")
                .header("sec-websocket-version", "13")
                .header(
                    "sec-websocket-key",
                    tokio_tungstenite::tungstenite::handshake::client::generate_key(),
                )
                .body(())
                .unwrap();
            let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
            while !opening.contains("event: status") {
                let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
                    .await
                    .expect("a frame")
                    .expect("the retained state")
                    .unwrap();
                if let tokio_tungstenite::tungstenite::Message::Text(said) = frame {
                    opening.push_str(&said);
                }
            }
            socket
        };
        assert!(opening.contains("\"facts\""), "{opening}");
        r.open_again().await;
        assert_eq!(rec.opened.lock().unwrap().len(), 2);

        let pressed = std::time::Instant::now();
        assert_eq!(r.toggle(&snap), None);
        assert!(pressed.elapsed() < Duration::from_millis(100));
        assert_eq!(r.shown(), Shown::Stopping);
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::Off);
        // Joined, not timed out: an off that needed the grace to abort
        // something was an off that left something running.
        assert!(
            pressed.elapsed() < Duration::from_secs(3),
            "off joined everything promptly: {:?}",
            pressed.elapsed()
        );
        assert!(reqwest::get(&url).await.is_err(), "nothing answers");
        // The socket that was open is over: its next read is the
        // end, not a wait.
        let ended = {
            use futures_util::StreamExt;
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    match socket.next().await {
                        None | Some(Err(_)) => return,
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) => return,
                        Some(Ok(_)) => {}
                    }
                }
            })
            .await
        };
        assert!(
            ended.is_ok(),
            "the open socket ended with the remote rather than hanging"
        );
        let freed = std::net::TcpListener::bind(("127.0.0.1", port)).is_ok();

        r.toggle(&snap);
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::On);
        if freed {
            assert_eq!(r.detail().unwrap(), url, "the repo's port, again");
        }
        r.stop().await;
        assert_eq!(r.shown(), Shown::Off);
        assert!(!r.hosting());
        assert!(reqwest::get(&url).await.is_err());
    }

    /// What a `clank remote` request needs from the loop is the pump
    /// alone: a real start and a real stop each complete and are
    /// answered while every notice is left unshown, as when an overlay
    /// holds the screen.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_is_answered_by_the_pump_while_its_notices_wait() {
        use super::super::remote_owner::{self, Served};
        use crate::cli::remote_control as rc;
        crate::cli::monitor::ensure_runtime_dir().unwrap();
        let repo = repo_with_config();
        let (mut r, _rec) = remote(repo.path(), true);
        let snap = snap();
        let mut served = Served::starting(repo.path());
        served.armed(None, &r);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut unshown = Vec::new();
        for (id, want, lands) in [
            ("pump-on", rc::Want::On, rc::Shown::On),
            ("pump-off", rc::Want::Off, rc::Shown::Off),
        ] {
            let request = rc::Request {
                id: id.into(),
                ask: want.into(),
                owner: remote_owner::me().unwrap(),
            };
            rc::write_atomic(&rc::request_path(repo.path(), id), &request).unwrap();
            tx.send(id.to_string()).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let answer = loop {
                unshown.extend(remote_owner::pump(&mut served, &mut r, &rx, &snap).await);
                if let Some(answer) = rc::read::<rc::Response>(&rc::result_path(repo.path(), id)) {
                    break answer;
                }
                assert!(std::time::Instant::now() < deadline, "{id} never answered");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            };
            assert_eq!(answer.outcome, rc::Outcome::Applied { shown: lands });
            let status: rc::Status = rc::read(&rc::status_path(repo.path())).unwrap();
            assert_eq!(status.shown, lands);
            assert!(
                !r.secrets().is_empty(),
                "the instance's credentials are kept for masking, after it too"
            );
        }
        r.stop().await;
    }

    /// A link request through the loop's pump: the pump returns before
    /// the owned host has minted it, the mint wakes the loop, and the
    /// next pump answers with the page's link. Single-threaded, so a
    /// mint awaited inside the pump would answer before it returned.
    #[tokio::test]
    async fn a_link_is_minted_off_the_pump_and_answered_when_it_wakes_the_loop() {
        use super::super::remote_owner::{self, Served};
        use crate::cli::remote_control as rc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        crate::cli::monitor::ensure_runtime_dir().unwrap();
        let repo = repo_with_config();
        let wakes = Arc::new(AtomicUsize::new(0));
        let woken = wakes.clone();
        let (mut r, _rec) = remote_waking(
            repo.path(),
            true,
            std::time::Duration::ZERO,
            crate::cli::web::STOP_GRACE,
            Arc::new(move || {
                woken.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let snap = snap();
        r.toggle(&snap);
        settle(&mut r, &snap).await;
        assert_eq!(r.shown(), Shown::On);
        let mut served = Served::starting(repo.path());
        served.armed(None, &r);
        let id = "pump-link";
        rc::write_atomic(
            &rc::request_path(repo.path(), id),
            &rc::Request {
                id: id.into(),
                ask: rc::Ask::Link,
                owner: remote_owner::me().unwrap(),
            },
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(id.to_string()).unwrap();
        let before = wakes.load(Ordering::SeqCst);
        remote_owner::pump(&mut served, &mut r, &rx, &snap).await;
        assert!(
            rc::read::<rc::Response>(&rc::result_path(repo.path(), id)).is_none(),
            "answered inside the pump"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while wakes.load(Ordering::SeqCst) == before {
            assert!(
                std::time::Instant::now() < deadline,
                "the mint never woke the loop"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        remote_owner::pump(&mut served, &mut r, &rx, &snap).await;
        let answer = rc::read::<rc::Response>(&rc::result_path(repo.path(), id))
            .expect("the woken turn answers");
        let rc::Outcome::Link { link } = &answer.outcome else {
            panic!("{answer:?}");
        };
        let shown = r.detail().unwrap();
        assert!(link.starts_with(&format!("{shown}/login?t=")), "{link}");
        let published = std::fs::read_to_string(rc::status_path(repo.path())).unwrap();
        assert!(!published.contains("login"), "{published}");
        r.stop().await;
    }

    /// A zellij that does not answer is a failed start with that
    /// reason, nothing started, and the switch tries again on the
    /// next press.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_that_fails_says_why_and_leaves_nothing() {
        let repo = repo_with_config();
        let (mut r, rec) = remote(repo.path(), false);
        let snap = snap();
        assert_eq!(
            r.toggle(&snap),
            None,
            "nothing to say until the task has tried"
        );
        let notices = settle(&mut r, &snap).await;
        assert_eq!(notices.len(), 1);
        assert!(notices[0].message.contains("did not answer"), "{notices:?}");
        assert_eq!(r.shown(), Shown::Failed);
        assert_eq!(r.detail().as_deref(), Some(notices[0].message.as_str()));
        assert!(rec.opened.lock().unwrap().is_empty());
        assert_eq!(
            crate::agent_store::web_port(repo.path()).unwrap(),
            None,
            "the port is sampled only once zellij has answered"
        );
        r.toggle(&snap);
        assert_eq!(r.shown(), Shown::Starting, "failed → a new try");
        r.stop().await;
    }

    /// A browser that will not open is said, the remote staying on;
    /// the opener's word about an earlier start is nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unopenable_browser_is_said_and_the_remote_stays_on() {
        let repo = repo_with_config();
        let (mut r, rec) = remote(repo.path(), true);
        let snap = snap();
        r.toggle(&snap);
        settle(&mut r, &snap).await;
        (rec.reports.lock().unwrap()[0])(Outcome::BrowserFailed {
            why: "no opener".into(),
        });
        let notices = r.drain(&snap).await;
        assert_eq!(notices.len(), 1);
        assert!(
            notices[0]
                .message
                .contains("could not open a browser: no opener")
        );
        // And it names the URL it actually tried. Naming a different
        // one sends the reader somewhere the feature did not go.
        let shown = r.detail().expect("still on");
        assert!(
            notices[0].message.starts_with(&shown),
            "the notice names the URL the row shows: {:?} vs {shown}",
            notices[0].message
        );
        assert_eq!(r.shown(), Shown::On);

        r.toggle(&snap);
        settle(&mut r, &snap).await;
        r.toggle(&snap);
        settle(&mut r, &snap).await;
        (rec.reports.lock().unwrap()[0])(Outcome::BrowserFailed { why: "late".into() });
        assert!(r.drain(&snap).await.is_empty(), "an earlier start's opener");
        r.stop().await;
    }
}
