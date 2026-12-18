//! The tunnel: a fixed public hostname forwarded to the remote's
//! port, by a provider chosen in the user config. Up means proven —
//! the TUI reaches its own nonce and its own event stream through
//! the public URL before the URL is shown — and one holder per
//! hostname, by a lease taken before the provider starts
//! (a-tunnel-is-a-switch-too).

use std::path::{Path, PathBuf};

pub use crate::config::TunnelSection;
use futures_util::future::BoxFuture;

/// How long a start has to come up: the provider's connect, then
/// the probe through the public URL, together.
pub const TUNNEL_GRACE: std::time::Duration = std::time::Duration::from_secs(60);
/// How long a stop waits for the provider to end before letting go
/// of it: the SDK's close, a child's exit.
pub const STOP_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// A tunnel provider: a fixed URL, and a start that yields the handle
/// the remote owns.
pub trait Provider: Send + Sync + 'static {
    /// The endpoint this provider ALREADY OWNS and will claim, when
    /// it knows the name before it starts — a configured URL, a
    /// command with a configured URL. `None` means the hostname does
    /// not exist until the tunnel is handed one, and can only be
    /// leased once the start reports it.
    fn reservation(&self) -> Option<String>;
    /// Start, and say the public URL the tunnel actually has.
    /// Start, and say the public URL the tunnel actually has. The
    /// deadline is the provider's OWN: one that waits for something
    /// — a child that has yet to announce its hostname — must give
    /// up by then and tear down what it started, because a caller
    /// that cancels it instead cannot run its cleanup.
    fn start(
        &self,
        port: u16,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'_, anyhow::Result<(String, Box<dyn Handle>)>>;
}

/// A running tunnel, ended by `stop` and nothing else. Stop answers
/// the provider's last words, if it has any — a child's stderr, read
/// to its end — for the reason when the tunnel did not come up.
pub trait Handle: Send + 'static {
    fn stop(self: Box<Self>) -> BoxFuture<'static, Option<String>>;
}

/// The public endpoint an URL names, provider-independent, for the
/// lease: host and port, lowercased, the path and a trailing slash
/// ignored — `https://clank.example.com/` and
/// `clank.example.com` are one endpoint (codex on 6f60efa).
pub fn endpoint_identity(url: &str) -> anyhow::Result<String> {
    let parsed = url::Url::parse(url)?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("the tunnel's URL `{url}` has no host"))?
        .to_ascii_lowercase();
    Ok(match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

/// What to say to a config that still names ngrok. A reason without
/// the replacement line is a reason that leaves the user to guess at
/// JSON.
/// The `url` is not decoration: it makes the endpoint CLAIMED, so
/// clank never has to read one off the child. The agent's endpoint
/// goes to its own terminal UI, not to stdout — `agent.log` is off by
/// default — so a recipe without it would wait for a line that never
/// comes and time out on a tunnel that came up fine.
pub const NGROK_RETIRED: &str = "the `ngrok` provider is gone: it wanted an account before \
     anything worked, and clank asked for a reserved domain on top of that.\n\n\
     The accountless tunnel needs neither:\n\n\
     \"tunnel\": { \"provider\": \"quick\" }\n\n\
     Or keep ngrok, through its own agent, naming the domain you \
     reserved on both sides:\n\n\
     \"tunnel\": { \"provider\": \"command\",\n\
     \u{20}            \"run\": [\"ngrok\", \"http\", \"--url\", \"https://you.ngrok.app\", \"{port}\"],\n\
     \u{20}            \"url\": \"https://you.ngrok.app\" }";

/// The provider the user config names, if any, with the grace a
/// start gets.
pub fn configured(
    home: Option<&Path>,
    spawn: std::sync::Arc<dyn Spawn>,
) -> anyhow::Result<Option<(std::sync::Arc<dyn Provider>, std::time::Duration)>> {
    let Some(home) = home else { return Ok(None) };
    let cfg = crate::door::read_user_config(home)?;
    let remote = cfg
        .get("remote")
        .cloned()
        .map(serde_json::from_value::<crate::config::RemoteSection>)
        .transpose()?;
    let Some(section) = remote.and_then(|r| r.tunnel) else {
        return Ok(None);
    };
    let provider: std::sync::Arc<dyn Provider> = match section {
        TunnelSection::Quick => std::sync::Arc::new(Quick),
        TunnelSection::Ngrok { .. } => anyhow::bail!(NGROK_RETIRED),
        TunnelSection::Command {
            run,
            url,
            url_contains,
        } => std::sync::Arc::new(Command {
            run,
            url,
            url_contains,
            spawn,
        }),
    };
    Ok(Some((provider, TUNNEL_GRACE)))
}

/// How long the graceful close gets on the isolated runtime before it
/// is dropped out from under whatever has not finished.
const CLOSE_BOUND: std::time::Duration = std::time::Duration::from_secs(2);

/// A graceful close, run on the isolated runtime: consumes the SDK
/// handles it captured.
type Close = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// A native connector on a runtime it owns, on a thread of its own.
/// Everything the connector spawns lives on that runtime; `shutdown`
/// asks the graceful close for a bound and then drops the runtime,
/// which cancels every task the connector left — the guarantee a
/// handle drop cannot give (codex on 22eed48).
struct Isolated {
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Isolated {
    /// Build the connector on a runtime it owns and hand its public
    /// value back, holding the handle across readiness so an
    /// abandoned start — the future dropped before readiness — tears
    /// the runtime down through `Drop`, not leaves it running
    /// (codex on c776ad1). The thread races the build against
    /// cancellation, so a stalled connect is abandoned too.
    async fn start<T: Send + 'static>(
        build: impl FnOnce() -> BoxFuture<'static, anyhow::Result<(T, Close)>> + Send + 'static,
    ) -> anyhow::Result<(T, Isolated)> {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<anyhow::Result<T>>();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(anyhow::anyhow!("tunnel runtime: {e}")));
                    return;
                }
            };
            rt.block_on(async move {
                // The signal fires on an explicit stop or on the
                // sender being dropped (an abandoned start): either
                // ends the build in flight and the running phase.
                let mut cancel = shutdown_rx;
                tokio::select! {
                    biased;
                    _ = &mut cancel => {}
                    built = build() => match built {
                        Ok((public, close)) => {
                            if ready_tx.send(Ok(public)).is_ok() {
                                let _ = cancel.await;
                                let _ = tokio::time::timeout(CLOSE_BOUND, close()).await;
                            }
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                        }
                    }
                }
            });
            // Dropping the runtime here cancels every task the
            // connector spawned, in the build phase or after.
        });
        let isolated = Isolated {
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
        };
        match ready_rx.await {
            Ok(Ok(public)) => Ok((public, isolated)),
            Ok(Err(e)) => Err(e),
            Err(_) => anyhow::bail!("the tunnel runtime ended before it came up"),
        }
    }

    /// Signal the graceful close, then wait for the thread — and so
    /// the runtime's drop — off the loop, within a bound.
    async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = tokio::time::timeout(
                STOP_BOUND,
                tokio::task::spawn_blocking(move || {
                    let _ = thread.join();
                }),
            )
            .await;
        }
    }
}

impl Drop for Isolated {
    /// The abandoned-start path: the start future was dropped before
    /// `shutdown` could run. Signal the thread and JOIN it here, so
    /// the runtime is gone before the caller (Tunnel::up) releases
    /// the lease. Bounded: the thread self-terminates on the signal
    /// within `CLOSE_BOUND`, then drops its runtime. `shutdown` takes
    /// both fields, so this is a no-op after the graceful path.
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// ---- the quick tunnel ----

/// Cloudflare's quick tunnel, spoken natively. No account, no
/// binary, and a hostname handed out at start — so it reserves
/// nothing and leases what it is given.
pub struct Quick;

struct QuickHandle {
    isolated: Isolated,
}

impl Provider for Quick {
    fn reservation(&self) -> Option<String> {
        None
    }
    fn start(
        &self,
        port: u16,
        _deadline: tokio::time::Instant,
    ) -> BoxFuture<'_, anyhow::Result<(String, Box<dyn Handle>)>> {
        Box::pin(async move {
            // On a runtime of its own: the connector spawns reactors
            // and per-stream work, and dropping that runtime is what
            // makes a stop total.
            let build = move || -> BoxFuture<'static, anyhow::Result<(String, Close)>> {
                Box::pin(async move {
                    let handle = cloudflare_quick_tunnel::QuickTunnelManager::new(port)
                        .start()
                        .await
                        .map_err(|e| anyhow::anyhow!("quick tunnel: {e}"))?;
                    let url = handle.url.clone();
                    let close: Close = Box::new(move || {
                        Box::pin(async move {
                            let _ = handle.shutdown().await;
                        })
                    });
                    Ok((url, close))
                })
            };
            let (url, isolated) = Isolated::start(build).await?;
            Ok((url, Box::new(QuickHandle { isolated }) as Box<dyn Handle>))
        })
    }
}

impl Handle for QuickHandle {
    fn stop(self: Box<Self>) -> BoxFuture<'static, Option<String>> {
        Box::pin(async move {
            self.isolated.shutdown().await;
            None
        })
    }
}

// ---- command ----

/// Starts a tunnel command: stdin null, stdout and stderr piped, in a
/// process group of its own that is killed when the returned child is
/// dropped unreaped. Injected because this crate cannot reach the
/// owner of process spawning, which lives in `clank`.
pub trait Spawn: Send + Sync {
    fn spawn(&self, program: &str, args: &[String]) -> std::io::Result<Spawned>;
}

/// A started tunnel command and its two output pipes.
pub struct Spawned {
    pub pid: u32,
    pub stdout: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
    pub stderr: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
    pub child: Box<dyn Started>,
}

pub trait Started: Send + Sync {
    /// Resolves once it exits, reaping it.
    fn wait(&mut self) -> BoxFuture<'_, std::io::Result<std::process::ExitStatus>>;
}

pub struct Command {
    spawn: std::sync::Arc<dyn Spawn>,
    run: Vec<String>,
    /// `None` when the child is the one who learns the hostname.
    url: Option<String>,
    /// Which of the child's URLs is the endpoint.
    url_contains: Option<String>,
}

struct CommandHandle {
    child: Box<dyn Started>,
    /// `None` once reaped: the group id may then name a stranger.
    pid: Option<u32>,
    /// What the child announced on stdout. Kept apart from stderr:
    /// one is where an endpoint is announced, the other is where
    /// diagnostics go, and the reason must not be read out of the
    /// announcement (codex on 49e387f).
    stdout: std::sync::Arc<std::sync::Mutex<String>>,
    /// The last of the child's stderr, kept for the reason when the
    /// tunnel does not come up; the reader ends at the pipe's EOF,
    /// and stop waits for it — for a bound — so the reason is whole.
    stderr: std::sync::Arc<std::sync::Mutex<String>>,
    reader: Option<tokio::task::JoinHandle<()>>,
    out_reader: Option<tokio::task::JoinHandle<()>>,
}

impl Provider for Command {
    fn reservation(&self) -> Option<String> {
        self.url
            .as_deref()
            .map(|u| u.trim_end_matches('/').to_string())
    }
    fn start(
        &self,
        port: u16,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'_, anyhow::Result<(String, Box<dyn Handle>)>> {
        Box::pin(async move {
            let argv: Vec<String> = self
                .run
                .iter()
                .map(|a| a.replace("{port}", &port.to_string()))
                .collect();
            let Some((program, args)) = argv.split_first() else {
                anyhow::bail!("tunnel command: `run` is empty");
            };
            // Its own process group: a wrapper's forwarding child is
            // the tunnel too, and stop ends the whole group, not the
            // one process that was spawned (codex on 6f60efa).
            // BOTH are announcement channels: cloudflared says its
            // hostname on stderr, the ssh services on stdout, and a
            // command that says it on the one we discarded looked like a
            // command that said nothing.
            let spawned = self
                .spawn
                .spawn(program, args)
                .map_err(|e| anyhow::anyhow!("tunnel command `{program}`: {e}"))?;
            let stderr = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
            let stdout = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
            let reader = Some(tail_into(spawned.stderr, stderr.clone()));
            let out_reader = Some(tail_into(spawned.stdout, stdout.clone()));
            let handle = CommandHandle {
                child: spawned.child,
                pid: Some(spawned.pid),
                stdout,
                stderr,
                reader,
                out_reader,
            };
            let url = match self.url.as_deref() {
                Some(u) => u.trim_end_matches('/').to_string(),
                // Allocated: the child was handed a hostname and
                // says it on its output. Wait for it rather than
                // guess — the caller's grace bounds the wait.
                None => match tokio::time::timeout_at(
                    deadline,
                    said_url(&handle, self.url_contains.as_deref()),
                )
                .await
                {
                    Ok(u) => u,
                    Err(_) => {
                        let said = end(Box::new(handle) as Box<dyn Handle>).await;
                        anyhow::bail!(
                            "the tunnel command printed no URL to read its hostname from{}",
                            said.map(|s| format!("\n{s}")).unwrap_or_default()
                        );
                    }
                },
            };
            Ok((url, Box::new(handle) as Box<dyn Handle>))
        })
    }
}

/// The first URL the child printed, waited for. The child announces
/// its allocated hostname on stderr — `cloudflared` and the ssh
/// services both do — so this watches the tail the reader is filling
/// rather than racing it for the pipe. Gives up only when the
/// CALLER bounds it, and tears the child down when the bound runs
/// out — a cancelled future cannot clean up after itself.
async fn said_url(handle: &CommandHandle, wanted: Option<&str>) -> String {
    loop {
        for said in [&handle.stdout, &handle.stderr] {
            if let Some(found) = pick_url(&said.lock().unwrap_or_else(|e| e.into_inner()), wanted) {
                return found;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Read a pipe into a bounded tail.
fn tail_into(
    pipe: impl tokio::io::AsyncRead + Unpin + Send + 'static,
    tail: std::sync::Arc<std::sync::Mutex<String>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut lines = tokio::io::BufReader::new(pipe).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
            t.push_str(&line);
            t.push('\n');
            if t.len() > 4096 {
                let cut = t.len() - 4096;
                let at = t
                    .char_indices()
                    .map(|(i, _)| i)
                    .find(|i| *i >= cut)
                    .unwrap_or(0);
                t.drain(..at);
            }
        }
    })
}

/// The endpoint among what a child printed: the first URL matching
/// the operator's selector, or — with no selector — the first URL at
/// all, which is the documented protocol.
fn pick_url(said: &str, wanted: Option<&str>) -> Option<String> {
    said.split_whitespace()
        .filter(|word| word.starts_with("https://") || word.starts_with("http://"))
        .map(|word| {
            word.trim_end_matches(|c: char| {
                matches!(c, '.' | ',' | ')' | ']' | '"' | '\'' | '|' | '>')
            })
            .trim_end_matches('/')
            .to_string()
        })
        .find(|url| wanted.is_none_or(|w| url.contains(w)))
}

/// A process group id that is safe to address.
///
/// `killpg(0, …)` signals the CALLER'S OWN group — in a test binary,
/// the whole session that ran it — and `killpg(1, …)` is not ours to
/// touch either. Both are one bad number away from a catastrophe, and
/// a validating `if` inside the signalling function is a statement
/// that can be deleted. So the rule lives in the type: `signal_group`
/// cannot be handed a number at all, and the only way to obtain one of
/// these is a constructor that refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pgid(rustix::process::Pid);

impl Pgid {
    fn new(group: i32) -> Option<Self> {
        (group > 1)
            .then(|| rustix::process::Pid::from_raw(group))
            .flatten()
            .map(Self)
    }
}

/// Whether any process of the group is left, zombies included.
fn group_alive(group: Pgid) -> bool {
    rustix::process::test_kill_process_group(group.0).is_ok()
}

fn signal_group(group: Pgid, signal: rustix::process::Signal) {
    let _ = rustix::process::kill_process_group(group.0, signal);
}

impl Handle for CommandHandle {
    fn stop(self: Box<Self>) -> BoxFuture<'static, Option<String>> {
        Box::pin(async move {
            let mut this = *self;
            if let Some(group) = this.pid.and_then(|pid| Pgid::new(pid as i32)) {
                signal_group(group, rustix::process::Signal::TERM);
                let _ = tokio::time::timeout(std::time::Duration::from_secs(1), this.child.wait())
                    .await;
                // The leader's exit says nothing of the group: a
                // forwarding child that ignores TERM is still the
                // tunnel, and is ended by name of the group
                // (codex on f248156).
                if group_alive(group) {
                    signal_group(group, rustix::process::Signal::KILL);
                    let _ = this.child.wait().await;
                    let gone = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
                    while group_alive(group) && tokio::time::Instant::now() < gone {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                }
            }
            let _ = this.child.wait().await;
            this.pid = None;
            // The reader ends at the pipe's EOF; one held open past
            // the bound by a process that left the group is aborted
            // and joined, not left behind.
            for reader in [this.reader.take(), this.out_reader.take()] {
                if let Some(mut r) = reader
                    && tokio::time::timeout(std::time::Duration::from_secs(1), &mut r)
                        .await
                        .is_err()
                {
                    r.abort();
                    let _ = r.await;
                }
            }
            let tail = this.stderr.lock().unwrap_or_else(|e| e.into_inner());
            let tail = tail.trim();
            (!tail.is_empty()).then(|| tail.to_string())
        })
    }
}

impl Drop for CommandHandle {
    /// Cancellation gets the SAME owned teardown as the deadline. A
    /// dropped future cannot await, so this is synchronous and
    /// bounded: the group is signalled and reaped here rather than
    /// left to `kill_on_drop`, which reaches only the one process
    /// that was spawned and leaves a wrapper's forwarding child and
    /// its pipes behind (codex on 49e387f).
    fn drop(&mut self) {
        if let Some(group) = self.pid.and_then(|pid| Pgid::new(pid as i32)) {
            signal_group(group, rustix::process::Signal::TERM);
            let gone = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while group_alive(group) && std::time::Instant::now() < gone {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if group_alive(group) {
                signal_group(group, rustix::process::Signal::KILL);
            }
        }
        // The pipes close with the group; the readers end on their
        // own, and an abort is the bound on one that does not.
        for reader in [self.reader.take(), self.out_reader.take()]
            .into_iter()
            .flatten()
        {
            reader.abort();
        }
    }
}

// ---- the lease ----

/// The tunnel process records its own PID. A server child must not
/// claim the TUI's inherited Zellij pane as its own location.
#[derive(serde::Serialize, serde::Deserialize)]
struct Holder {
    pid: i32,
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    pane: Option<String>,
    at: String,
}

impl Holder {
    fn here() -> Self {
        Self {
            pid: std::process::id() as i32,
            session: None,
            pane: None,
            at: time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default(),
        }
    }

    fn describe(&self) -> String {
        let mut out = format!("pid {}", self.pid);
        if let Some(session) = &self.session {
            out.push_str(&format!(" in session {session}"));
            if let Some(pane) = &self.pane {
                out.push_str(&format!(" (pane {pane})"));
            }
        }
        out.push_str(&format!(" since {}", self.at));
        out
    }
}

/// One holder per endpoint, user-wide: `~/.clank/remote/<identity>.lock`,
/// flocked, the holder recorded for the refusal. Released on drop.
pub struct Lease {
    _file: std::fs::File,
}

fn lease_path(home: &Path, identity: &str) -> PathBuf {
    let name: String = identity
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    home.join(".clank/remote").join(format!("{name}.lock"))
}

impl Lease {
    /// Claim `identity`; refused with the holder's description when
    /// another process has it. A refusal is tried again for a moment
    /// first: a child this process is forking at that instant holds
    /// every open file until it execs, this one included.
    pub fn take(home: &Path, identity: &str) -> anyhow::Result<Self> {
        use std::io::Write;
        let path = lease_path(home, identity);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| anyhow::anyhow!("opening `{}`: {e}", path.display()))?;
        let mut tries = 0;
        loop {
            if clank_user_config::lease::take(&file)? {
                break;
            }
            tries += 1;
            if tries >= 2 {
                let holder = std::fs::read(&path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Holder>(&b).ok())
                    .map(|h| h.describe())
                    .unwrap_or_else(|| "another process".to_string());
                anyhow::bail!("tunnel `{identity}` is held by {holder}");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = file.set_len(0);
        if let Ok(body) = serde_json::to_vec(&Holder::here()) {
            let _ = file.write_all(&body);
            let _ = file.flush();
        }
        Ok(Self { _file: file })
    }
}

// ---- readiness ----

/// Why the public URL is not this remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotUp {
    /// Nothing answered `/instance` within the grace.
    NoAnswer(String),
    /// The name the tunnel came up on was never published. The
    /// tunnel itself may be perfectly healthy: this says the edge
    /// could not be found, not that it would not answer.
    NoName(String),
    /// `/instance` answered with another remote's nonce.
    AnotherInstance,
    /// The route answers but the live channel does not: a tunnel
    /// that will not carry a WebSocket cannot carry the page.
    NoStream(String),
}

impl std::fmt::Display for NotUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotUp::NoAnswer(why) => write!(f, "not reachable through the tunnel: {why}"),
            NotUp::NoName(why) => write!(f, "the tunnel's name never appeared in DNS: {why}"),
            NotUp::AnotherInstance => write!(f, "another clank remote answers at that URL"),
            NotUp::NoStream(why) => write!(
                f,
                "the tunnel does not carry websockets, which the page lives on: {why}"
            ),
        }
    }
}

/// An error AND what caused it. `reqwest`'s own `Display` says only
/// "error sending request for url (…)" and drops the chain beneath —
/// the dns failure, the refused connection, the certificate — which
/// is the part that says what to do about it. A reason nobody can
/// read is a reason nobody can act on.
fn because(e: &(dyn std::error::Error + 'static)) -> String {
    let mut said = e.to_string();
    let mut source = e.source();
    while let Some(next) = source {
        let text = next.to_string();
        // Chains often repeat themselves; say each thing once.
        if !said.contains(&text) {
            said.push_str(": ");
            said.push_str(&text);
        }
        source = next.source();
    }
    said
}

/// Prove the public URL is this remote, and live: `GET /instance`
/// answers `nonce` (retried until the deadline), then
/// `/instance/stream` delivers its first event before it.
pub async fn probe(
    url: &str,
    nonce: &str,
    deadline: tokio::time::Instant,
    pin: Option<std::net::SocketAddr>,
) -> Result<(), NotUp> {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .ok_or_else(|| NotUp::NoName(format!("`{url}` has no host")))?;
    let mut building = reqwest::Client::builder().timeout(std::time::Duration::from_secs(5));
    if let Some(addr) = pin {
        building = building.resolve(&host, addr);
    }
    let client = building
        .build()
        .map_err(|e| NotUp::NoAnswer(e.to_string()))?;
    loop {
        let last = match client.get(format!("{url}/instance")).send().await {
            Ok(r) if r.status().is_success() => match r.json::<serde_json::Value>().await {
                Ok(v) if v["nonce"] == nonce => break,
                Ok(_) => return Err(NotUp::AnotherInstance),
                Err(e) => because(&e),
            },
            Ok(r) => format!("HTTP {}", r.status()),
            Err(e) => because(&e),
        };
        if tokio::time::Instant::now() + std::time::Duration::from_secs(1) >= deadline {
            return Err(NotUp::NoAnswer(last));
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    // The route answering is not the page working: the live channel
    // is a WebSocket, so the probe opens one and waits for the frame
    // the readiness socket sends at once. A tunnel that routes but
    // will not carry an upgrade fails HERE rather than later, in a
    // browser, silently.
    let socket = async {
        let ws = url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let asked = format!("{ws}/instance/stream");
        let (mut socket, _) = match pin {
            // The pin has to reach the socket too, or the half of the
            // probe that proves the page works is the half that asks
            // the resolver we went out of our way to avoid.
            Some(addr) => {
                use tokio_tungstenite::tungstenite::client::IntoClientRequest;
                let request = asked.into_client_request().map_err(|e| because(&e))?;
                let tcp = tokio::net::TcpStream::connect(addr)
                    .await
                    .map_err(|e| because(&e))?;
                tokio_tungstenite::client_async_tls_with_config(request, tcp, None, None)
                    .await
                    .map_err(|e| because(&e))?
            }
            None => tokio_tungstenite::connect_async(asked)
                .await
                .map_err(|e| because(&e))?,
        };
        loop {
            match futures_util::StreamExt::next(&mut socket).await {
                Some(Ok(tokio_tungstenite::tungstenite::Message::Text(said))) => {
                    return if said.contains(nonce) {
                        Ok(())
                    } else {
                        Err(format!("another instance answered: {said}"))
                    };
                }
                // A ping or an empty frame is not the answer yet.
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(because(&e)),
                None => return Err("the socket closed before its first frame".to_string()),
            }
        }
    };
    match tokio::time::timeout_at(deadline, socket).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(why)) => Err(NotUp::NoStream(why)),
        Err(_) => Err(NotUp::NoStream("no frame within the grace".to_string())),
    }
}

/// The address `url`'s host is published at, found without ever
/// asking a caching resolver about that host.
async fn find(
    url: &str,
    deadline: tokio::time::Instant,
    ask: &dyn super::dns::Ask,
) -> Result<std::net::SocketAddr, NotUp> {
    let parsed = url::Url::parse(url).map_err(|e| NotUp::NoName(e.to_string()))?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| NotUp::NoName(format!("`{url}` has no port")))?;
    // `host_str` keeps the brackets on an IPv6 literal, which no
    // address parser accepts; the typed host is the one that says
    // what it actually is.
    let domain = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => return Ok(std::net::SocketAddr::new(ip.into(), port)),
        Some(url::Host::Ipv6(ip)) => return Ok(std::net::SocketAddr::new(ip.into(), port)),
        Some(url::Host::Domain(name)) => name.to_string(),
        None => return Err(NotUp::NoName(format!("`{url}` has no host"))),
    };
    super::dns::address(ask, &domain, port, deadline)
        .await
        .map_err(NotUp::NoName)
}

/// What a start brings up, if the user config names a tunnel: the
/// provider, the grace the whole start gets, and the switch that
/// aborts it — the TUI quitting, or the remote switched off, while
/// it is still coming up.
pub struct Start {
    pub provider: std::sync::Arc<dyn Provider>,
    pub grace: std::time::Duration,
    pub abort: tokio::sync::watch::Receiver<bool>,
    /// How the minted name is looked up. Injected for the same
    /// reason the provider is: a test cannot wait on real DNS.
    pub ask: std::sync::Arc<dyn super::dns::Ask>,
}

/// A tunnel the remote owns: leased, started, proven. `stop` ends
/// it and releases the endpoint.
pub struct Tunnel {
    pub url: String,
    handle: Option<Box<dyn Handle>>,
    /// Held for the life of the tunnel, whether it was claimed
    /// before the start or leased once the start named it.
    _lease: Option<Lease>,
}

impl Tunnel {
    /// Lease the endpoint, start the provider, prove the URL — all
    /// within the grace, and all abandoned on the abort: a failure at
    /// any step leaves nothing running and says why.
    pub async fn up(
        start: &mut Start,
        home: &Path,
        port: u16,
        nonce: &str,
    ) -> anyhow::Result<Self> {
        let deadline = tokio::time::Instant::now() + start.grace;
        // A CLAIMED endpoint is leased before its connector runs: a
        // second connector against an owned hostname is not refused
        // by the service — a named tunnel joins as a replica and the
        // edge routes to the wrong instance — and no teardown undoes
        // that interval. An ALLOCATED one has no name to lease yet.
        let reservation = start.provider.reservation();
        let claimed = match &reservation {
            Some(url) => Some(Lease::take(home, &endpoint_identity(url)?)?),
            None => None,
        };
        let (url, handle) = tokio::select! {
            _ = abandoned(&mut start.abort) => anyhow::bail!("the start was abandoned"),
            // The provider gives up AT the deadline and tears down
            // what it started; this outer bound is the backstop for
            // a provider that does not, and so must fall a little
            // later — sharing the instant would cancel the cleanup.
            started = tokio::time::timeout_at(deadline + STOP_BOUND, start.provider.start(port, deadline)) => match started {
                Ok(Ok(up)) => up,
                Ok(Err(e)) => return Err(e),
                Err(_) => anyhow::bail!(
                    "the tunnel did not come up within {}s: still connecting",
                    start.grace.as_secs()
                ),
            },
        };
        let settled = async {
            if let Some(reserved) = &reservation {
                // A reservation the tunnel contradicts is an error,
                // not a hostname to adopt silently.
                let (want, got) = (endpoint_identity(reserved)?, endpoint_identity(&url)?);
                if want != got {
                    anyhow::bail!("reserved `{want}` but the tunnel came up on `{got}`");
                }
                return Ok(None);
            }
            // Allocated: the name exists now, so lease it now. Safe
            // to lease late precisely because a freshly allocated
            // name has no other holder.
            Ok(Some(Lease::take(home, &endpoint_identity(&url)?)?))
        }
        .await;
        let allocated = match settled {
            Ok(lease) => lease,
            Err(why) => {
                return Err(match end(handle).await {
                    Some(said) => anyhow::anyhow!("{why}\n{said}"),
                    None => why,
                });
            }
        };
        // Only an ALLOCATED name carries the hazard: it was minted by
        // this start, seconds ago, and asking a caching resolver about
        // it before it is published burns it for half an hour. A
        // claimed name pre-dates the start and already resolves, so
        // the ordinary path is both correct and safe for it — and
        // staying on it keeps us out of CNAME chains and split-horizon
        // setups we have no business second-guessing.
        let minted = reservation.is_none();
        let ask = start.ask.clone();
        let pinned = tokio::select! {
            _ = abandoned(&mut start.abort) => Err(anyhow::anyhow!("the start was abandoned")),
            found = async {
                match minted {
                    false => Ok(None),
                    true => find(&url, deadline, ask.as_ref())
                        .await
                        .map(Some)
                        .map_err(|e| anyhow::anyhow!("{e}")),
                }
            } => found,
        };
        let pin = match pinned {
            Ok(pin) => pin,
            Err(why) => {
                return Err(match end(handle).await {
                    Some(said) => anyhow::anyhow!("{why}\n{said}"),
                    None => why,
                });
            }
        };
        let proven = tokio::select! {
            _ = abandoned(&mut start.abort) => Err(anyhow::anyhow!("the start was abandoned")),
            probed = probe(&url, nonce, deadline, pin) => probed.map_err(|e| anyhow::anyhow!("{e}")),
        };
        if let Err(why) = proven {
            return Err(match end(handle).await {
                Some(said) => anyhow::anyhow!("{why}\n{said}"),
                None => why,
            });
        }
        Ok(Self {
            url,
            handle: Some(handle),
            _lease: claimed.or(allocated),
        })
    }

    pub async fn stop(mut self) {
        if let Some(h) = self.handle.take() {
            let _ = end(h).await;
        }
    }
}

/// Resolves when the abort is thrown; a sender that is simply gone
/// is nobody throwing it, and never resolves.
async fn abandoned(abort: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if abort.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *abort.borrow() {
            return;
        }
    }
}

/// End a handle, for a bound: past it the handle is dropped, which
/// kills a child and closes an SDK session without waiting.
async fn end(handle: Box<dyn Handle>) -> Option<String> {
    tokio::time::timeout(STOP_BOUND, handle.stop())
        .await
        .unwrap_or(None)
}

#[cfg(test)]
mod tests {
    /// Starts the tunnel command as production does, without `clank`.
    struct Fixture;

    struct FixtureChild(tokio::process::Child);

    impl super::Started for FixtureChild {
        fn wait(
            &mut self,
        ) -> futures_util::future::BoxFuture<'_, std::io::Result<std::process::ExitStatus>>
        {
            Box::pin(self.0.wait())
        }
    }

    impl super::Spawn for Fixture {
        fn spawn(&self, program: &str, args: &[String]) -> std::io::Result<super::Spawned> {
            let mut child = tokio::process::Command::new(program)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .process_group(0)
                .kill_on_drop(true)
                .spawn()?;
            Ok(super::Spawned {
                pid: child.id().unwrap_or(0),
                stdout: Box::new(child.stdout.take().expect("piped")),
                stderr: Box::new(child.stderr.take().expect("piped")),
                child: Box::new(FixtureChild(child)),
            })
        }
    }

    fn fixture() -> std::sync::Arc<dyn super::Spawn> {
        std::sync::Arc::new(Fixture)
    }

    use super::*;
    use crate::origin::{alone_on_its_connection, repaired};
    use std::time::Duration;

    fn err_of<T>(r: anyhow::Result<T>) -> String {
        match r {
            Ok(_) => panic!("expected an error"),
            Err(e) => format!("{e:#}"),
        }
    }

    /// A public endpoint as a tunnel would present this remote: it
    /// answers `/instance` with `nonce`, and `/instance/stream` with
    /// the event (`streams`), with nothing ever (`hangs`), or not at
    /// all.
    async fn fake_public(
        nonce: &'static str,
        streams: bool,
        hangs: bool,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let Ok(stream) = repaired(stream).await else {
                    continue;
                };
                let io = hyper_util::rt::TokioIo::new(stream);
                let svc = hyper::service::service_fn(
                    move |mut req: hyper::Request<hyper::body::Incoming>| async move {
                        use http_body_util::{BodyExt, Full};
                        let reply = |status: u16, body: String, ctype: &str| {
                            hyper::Response::builder()
                                .status(status)
                                .header("content-type", ctype)
                                .body(Full::new(hyper::body::Bytes::from(body)).boxed())
                                .unwrap()
                        };
                        if req.uri().path() == "/instance" {
                            // The double stands in for OUR server, so
                            // it closes after an ordinary response the
                            // same way: otherwise the connector pools
                            // this socket and sends the handshake down
                            // it, where the repair cannot reach.
                            let mut resp = reply(
                                200,
                                serde_json::json!({ "nonce": nonce }).to_string(),
                                "application/json",
                            );
                            alone_on_its_connection(&mut resp);
                            return Ok::<_, std::convert::Infallible>(resp);
                        }
                        if req.uri().path() != "/instance/stream" || (!streams && !hangs) {
                            let mut resp = reply(404, "no".to_string(), "text/plain");
                            alone_on_its_connection(&mut resp);
                            return Ok(resp);
                        }
                        // The live channel as a tunnel would present
                        // it: an upgrade that speaks at once, or one
                        // that upgrades and then says nothing —
                        // which is how a buffering edge looks.
                        let Ok((response, socket)) = hyper_tungstenite::upgrade(&mut req, None)
                        else {
                            return Ok(reply(400, "not a websocket".into(), "text/plain"));
                        };
                        tokio::spawn(async move {
                            use futures_util::SinkExt;
                            let Ok(mut socket) = socket.await else { return };
                            if streams
                                && socket
                                    .send(hyper_tungstenite::tungstenite::Message::text(nonce))
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                            std::future::pending::<()>().await;
                        });
                        Ok(response.map(|b| b.map_err(|e| match e {}).boxed()))
                    },
                );
                tokio::spawn(async move {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, svc)
                        .with_upgrades()
                        .await;
                });
            }
        });
        (url, task)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "live: needs cloudflared and the internet"]
    async fn a_real_quick_tunnel_comes_up() {
        let home = tempfile::tempdir().unwrap();
        let (url, _srv) = fake_public("n1", true, false).await;
        let port: u16 = url
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .parse()
            .unwrap();
        let mut up = start(
            Command {
                spawn: fixture(),
                run: vec![
                    "cloudflared".to_string(),
                    "tunnel".to_string(),
                    "--url".to_string(),
                    "http://localhost:{port}".to_string(),
                    "--no-autoupdate".to_string(),
                ],
                url: None,
                url_contains: Some("trycloudflare.com".to_string()),
            },
            90,
        );
        let began = std::time::Instant::now();
        let tunnel = Tunnel::up(&mut up, home.path(), port, "n1").await.unwrap();
        println!("LIVE: up at {} in {:?}", tunnel.url, began.elapsed());
        tunnel.stop().await;
    }

    /// An IPv6 literal is already an address. `host_str` keeps the
    /// brackets, which no address parser accepts, so the typed host
    /// is what decides — otherwise `[::1]` goes looking for a zone.
    #[tokio::test]
    async fn an_ipv6_literal_is_an_address_not_a_name() {
        let never = Never;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        assert_eq!(
            find("http://[::1]:8080", deadline, &never).await,
            Ok("[::1]:8080".parse().unwrap())
        );
        assert_eq!(
            find("http://127.0.0.1:8080", deadline, &never).await,
            Ok("127.0.0.1:8080".parse().unwrap())
        );
        assert_eq!(
            find("https://[2606:4700::1111]/x", deadline, &never).await,
            Ok("[2606:4700::1111]:443".parse().unwrap())
        );
    }

    /// A resolver that is never allowed to be asked.
    struct Never;

    impl crate::dns::Ask for Never {
        fn zone_servers<'a>(
            &'a self,
            _: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Vec<String>, String>> + Send + 'a>,
        > {
            panic!("an address was sent to DNS")
        }
        fn addresses<'a>(
            &'a self,
            _: &'a str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<Vec<std::net::IpAddr>, String>> + Send + 'a,
            >,
        > {
            panic!("an address was sent to DNS")
        }
        fn direct<'a>(
            &'a self,
            _: &'a [std::net::SocketAddr],
            _: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<crate::dns::Reply, String>> + Send + 'a>,
        > {
            panic!("an address was sent to DNS")
        }
    }

    /// A resolver that accepts the question and never answers.
    struct Stalled;

    impl crate::dns::Ask for Stalled {
        fn zone_servers<'a>(
            &'a self,
            _: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Vec<String>, String>> + Send + 'a>,
        > {
            Box::pin(std::future::pending())
        }
        fn addresses<'a>(
            &'a self,
            _: &'a str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<Vec<std::net::IpAddr>, String>> + Send + 'a,
            >,
        > {
            Box::pin(std::future::pending())
        }
        fn direct<'a>(
            &'a self,
            _: &'a [std::net::SocketAddr],
            _: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<crate::dns::Reply, String>> + Send + 'a>,
        > {
            Box::pin(std::future::pending())
        }
    }

    /// Switching the remote off while DNS is still pending must end
    /// the start and take the connector with it. DNS is part of the
    /// start's lifecycle, not a step outside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_abort_during_discovery_ends_the_connector() {
        let home = tempfile::tempdir().unwrap();
        let pidfile = home.path().join("pid");
        let (quit, abort) = tokio::sync::watch::channel(false);
        let mut up = Start {
            provider: std::sync::Arc::new(Command {
                spawn: fixture(),
                run: vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    format!(
                        "echo $$ > '{}'; echo 'at http://stalled.example:1' >&2; exec sleep 100",
                        pidfile.display()
                    ),
                ],
                url: None,
                url_contains: Some("stalled.example".to_string()),
            }),
            grace: Duration::from_secs(60),
            abort,
            ask: std::sync::Arc::new(Stalled),
        };
        let running = tokio::spawn(async move {
            let home = home;
            let why = err_of(Tunnel::up(&mut up, home.path(), 4242, "n1").await);
            (why, pid_from(&pidfile).await)
        });
        // Let the child announce and DNS get under way, then quit.
        tokio::time::sleep(Duration::from_millis(600)).await;
        quit.send(true).unwrap();
        let (why, pid) = tokio::time::timeout(Duration::from_secs(10), running)
            .await
            .expect("the abort must not wait for DNS")
            .unwrap();
        assert!(why.contains("abandoned"), "{why}");
        for _ in 0..40 {
            if !alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the connector outlived the abandoned start");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "live: needs the internet"]
    async fn a_real_native_quick_tunnel_comes_up() {
        let home = tempfile::tempdir().unwrap();
        let (url, _srv) = fake_public("n1", true, false).await;
        let port: u16 = url
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .parse()
            .unwrap();
        let mut up = Start {
            provider: std::sync::Arc::new(Quick),
            grace: Duration::from_secs(90),
            abort: tokio::sync::watch::channel(false).1,
            ask: std::sync::Arc::new(crate::dns::Net::default()),
        };
        let began = std::time::Instant::now();
        let tunnel = match Tunnel::up(&mut up, home.path(), port, "n1").await {
            Ok(t) => t,
            // The regression this plan exists for lands HERE. Printing
            // it and returning would let the bug ship green.
            Err(e) => panic!("the native connector must carry the page's socket: {e:#}"),
        };
        println!("LIVE quick: UP at {} in {:?}", tunnel.url, began.elapsed());
        tunnel.stop().await;
    }

    /// Can the native connector pump a websocket AT ALL, given an
    /// origin that answers 101 correctly? Isolates the crate from
    /// clank's server.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "live: needs the internet"]
    async fn can_the_native_connector_pump_a_socket() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = s.read(&mut buf).await else {
                        return;
                    };
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let key = head
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("sec-websocket-key:"))
                        .map(|l| l.split(':').nth(1).unwrap().trim().to_string());
                    let Some(key) = key else {
                        let _ = s
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
                            .await;
                        return;
                    };
                    use base64::Engine as _;
                    use sha1::Digest as _;
                    let mut h = sha1::Sha1::new();
                    h.update(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
                    let accept = base64::engine::general_purpose::STANDARD.encode(h.finalize());
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                         Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                    // One unmasked text frame: {"hello":1}
                    let payload = br#"{"hello":1}"#;
                    let mut frame = vec![0x81u8, payload.len() as u8];
                    frame.extend_from_slice(payload);
                    let _ = s.write_all(&frame).await;
                    let _ = s.flush().await;
                    tokio::time::sleep(Duration::from_secs(20)).await;
                });
            }
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let (url, handle) = Quick.start(port, deadline).await.expect("quick started");
        println!("LIVE pump url: {url}");
        let ws = url.replacen("https://", "wss://", 1);
        let outcome = async {
            let (mut sock, resp) = tokio::time::timeout(
                Duration::from_secs(25),
                tokio_tungstenite::connect_async(format!("{ws}/instance/stream")),
            )
            .await
            .map_err(|_| "the handshake timed out".to_string())?
            .map_err(|e| format!("the handshake failed: {e}"))?;
            let status = resp.status();
            let frame = tokio::time::timeout(
                Duration::from_secs(10),
                futures_util::StreamExt::next(&mut sock),
            )
            .await
            .map_err(|_| "no frame before the deadline".to_string())?;
            match frame {
                Some(Ok(m)) => Ok((status, m)),
                other => Err(format!("no frame: {other:?}")),
            }
        }
        .await;
        // Tear the tunnel down BEFORE asserting, so a failure does not
        // leave a connector running.
        let _ = end(handle).await;
        let (status, frame) = outcome.unwrap_or_else(|why| {
            panic!("the connector must pump a socket given a 101 origin: {why}")
        });
        assert_eq!(status, 101, "the edge carried the upgrade");
        assert!(
            matches!(&frame, tokio_tungstenite::tungstenite::Message::Text(t) if t.contains("hello")),
            "the origin's frame arrived whole: {frame:?}"
        );
        println!("LIVE pump: {status}, frame {frame:?}");
    }

    /// clank's own error statuses reach the client through a native quick
    /// tunnel with their status, content type and JSON body intact, and a
    /// 502 or 504 does not: the edge answers those with its own page.
    /// Observed 18 Dec 2026 on cloudflare-quick-tunnel 0.3.1: 400, 409,
    /// 422, 424, 500 and 503 kept; 502 and 504 became `error code: N`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "live: needs the internet"]
    async fn which_error_statuses_keep_their_body_through_a_quick_tunnel() {
        const KEPT: &[u16] = &[
            clank_web::request::REFUSED,
            clank_web::request::OUTCOME_UNKNOWN,
        ];
        const REWRITTEN: &[u16] = &[502, 504];
        const CANDIDATES: &[u16] = &[400, 409, 422, 424, 500, 502, 503, 504];
        let body_for = |status: u16| {
            serde_json::json!({"code": "probe", "why": format!("the origin's own reason {status}")})
                .to_string()
        };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let origin = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let Ok(stream) = repaired(stream).await else {
                    continue;
                };
                let io = hyper_util::rt::TokioIo::new(stream);
                let svc = hyper::service::service_fn(
                    move |req: hyper::Request<hyper::body::Incoming>| async move {
                        use http_body_util::Full;
                        let status = req
                            .uri()
                            .path()
                            .strip_prefix("/status/")
                            .and_then(|s| s.parse::<u16>().ok())
                            .unwrap_or(404);
                        let mut resp = hyper::Response::builder()
                            .status(status)
                            .header("content-type", "application/json")
                            .body(Full::new(hyper::body::Bytes::from(body_for(status))))
                            .unwrap();
                        alone_on_its_connection(&mut resp);
                        Ok::<_, std::convert::Infallible>(resp)
                    },
                );
                tokio::spawn(async move {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, svc)
                        .await;
                });
            }
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let (url, handle) = Quick.start(port, deadline).await.expect("quick started");
        println!("LIVE statuses: native quick tunnel, cloudflare-quick-tunnel 0.3.1, at {url}");
        // A fresh name is negatively cached by an ordinary resolver for
        // minutes, so the client is pinned to the zone's own answer.
        let host = url::Url::parse(&url)
            .unwrap()
            .host_str()
            .unwrap()
            .to_string();
        let pin = crate::dns::address(&crate::dns::Net::default(), &host, 443, deadline)
            .await
            .expect("the quick tunnel's name was published");
        let client = reqwest::Client::builder()
            .resolve(&host, pin)
            .build()
            .unwrap();
        let post = |status: u16| {
            client
                .post(format!("{url}/status/{status}"))
                .header("content-type", "application/json")
                .body(r#"{"text":"probe"}"#)
                .send()
        };
        let observed = async {
            let ready = tokio::time::Instant::now() + Duration::from_secs(60);
            loop {
                let last = match post(200).await {
                    Ok(resp) if resp.status() == 200 => match resp.text().await {
                        Ok(body) if body == body_for(200) => break,
                        other => format!("200 with {other:?}"),
                    },
                    Ok(resp) => format!("HTTP {}", resp.status()),
                    Err(e) => because(&e),
                };
                if tokio::time::Instant::now() > ready {
                    return Err(format!("the tunnel never carried the origin's 200: {last}"));
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let mut observed = Vec::new();
            for &status in CANDIDATES {
                let resp = post(status)
                    .await
                    .map_err(|e| format!("POST {status}: {e}"))?;
                let got = resp.status().as_u16();
                let ctype = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let body = resp
                    .text()
                    .await
                    .map_err(|e| format!("body {status}: {e}"))?;
                observed.push((status, got, ctype, body));
            }
            Ok(observed)
        }
        .await;
        let _ = end(handle).await;
        origin.abort();
        let observed = observed.unwrap_or_else(|why| panic!("{why}"));
        for (status, got, ctype, body) in &observed {
            let kept = got == status && ctype == "application/json" && *body == body_for(*status);
            println!("LIVE status {status}: got {got} {ctype:?} kept={kept} body={body:?}");
        }
        for status in KEPT.iter().chain(REWRITTEN) {
            assert!(CANDIDATES.contains(status), "{status} is probed");
        }
        for (status, got, ctype, body) in &observed {
            if KEPT.contains(status) {
                assert_eq!(
                    (got, ctype.as_str(), body.as_str()),
                    (status, "application/json", body_for(*status).as_str()),
                    "{status} must reach the client as the origin sent it"
                );
            }
            if REWRITTEN.contains(status) {
                assert_ne!(body, &body_for(*status), "{status} is the edge's own page");
            }
        }
    }

    /// The pin is what the probe connects to — both halves of it.
    /// The name here is reserved by RFC 2606 never to resolve, so a
    /// probe that succeeds can only have used the address, and one
    /// that fails without it proves the name was never the route.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_probe_connects_to_the_pin_not_the_name() {
        let grace = || tokio::time::Instant::now() + Duration::from_secs(3);
        let (url, _srv) = fake_public("n1", true, false).await;
        let addr: std::net::SocketAddr = url.strip_prefix("http://").unwrap().parse().unwrap();
        let named = format!("http://pinned.invalid:{}", addr.port());

        assert_eq!(probe(&named, "n1", grace(), Some(addr)).await, Ok(()));
        assert!(
            matches!(
                probe(&named, "n1", grace(), None).await,
                Err(NotUp::NoAnswer(_))
            ),
            "without the pin the name must be what fails"
        );
    }

    /// A CLAIMED endpoint keeps the ordinary resolver: it pre-dates
    /// the start, so there is no unpublished name to protect, and the
    /// failure it reports is the ordinary one. An ALLOCATED name takes
    /// the authoritative path, and says so when the name is the thing
    /// that is missing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_a_minted_name_takes_the_authoritative_path() {
        let home = tempfile::tempdir().unwrap();
        let unresolvable = "http://nope.invalid:1".to_string();

        let mut up = start(
            Command {
                spawn: fixture(),
                run: vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    "exec sleep 100".to_string(),
                ],
                url: Some(unresolvable.clone()),
                url_contains: None,
            },
            3,
        );
        let why = err_of(Tunnel::up(&mut up, home.path(), 4242, "n1").await);
        assert!(
            why.contains("not reachable through the tunnel"),
            "a claimed name keeps the ordinary path: {why}"
        );
        assert!(
            !why.contains("never appeared in DNS"),
            "a claimed name must not take the authoritative path: {why}"
        );

        let mut up = start(
            Command {
                spawn: fixture(),
                run: vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    format!("echo 'at {unresolvable}' >&2; exec sleep 100"),
                ],
                url: None,
                url_contains: Some("nope.invalid".to_string()),
            },
            3,
        );
        let why = err_of(Tunnel::up(&mut up, home.path(), 4242, "n1").await);
        assert!(
            why.contains("never appeared in DNS"),
            "a minted name takes the authoritative path: {why}"
        );
    }

    /// Up is the nonce read back AND the first event of the stream
    /// delivered: another nonce is another remote; a route without
    /// a stream, or a stream that never delivers, is a tunnel that
    /// buffers; nothing answering is nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_probe_proves_the_nonce_and_the_stream() {
        let grace = || tokio::time::Instant::now() + Duration::from_secs(3);
        let (url, _srv) = fake_public("n1", true, false).await;
        assert_eq!(probe(&url, "n1", grace(), None).await, Ok(()));
        assert_eq!(
            probe(&url, "n2", grace(), None).await,
            Err(NotUp::AnotherInstance),
            "another remote's nonce"
        );
        let (url, _srv) = fake_public("n1", false, false).await;
        assert!(
            matches!(probe(&url, "n1", grace(), None).await, Err(NotUp::NoStream(why)) if why.contains("404")),
            "a route without a stream"
        );
        let (url, _srv) = fake_public("n1", false, true).await;
        let started = std::time::Instant::now();
        assert!(
            matches!(probe(&url, "n1", grace(), None).await, Err(NotUp::NoStream(why)) if why.contains("grace")),
            "a stream that never delivers"
        );
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "bounded by the grace"
        );
        let dead = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://127.0.0.1:{}", dead.local_addr().unwrap().port());
        drop(dead);
        let started = std::time::Instant::now();
        assert!(matches!(
            probe(&url, "n1", grace(), None).await,
            Err(NotUp::NoAnswer(_))
        ));
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "bounded by the grace"
        );
    }

    /// The reason a probe failed must name the CAUSE, not just the
    /// request: reqwest says "error sending request for url (…)" and
    /// hides the dns failure or refused connection beneath it, which
    /// is the part that says what to do.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_probe_says_what_actually_went_wrong() {
        // Nothing is listening here.
        let dead = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let url = format!("http://127.0.0.1:{}", dead.local_addr().unwrap().port());
        drop(dead);
        let why = match probe(
            &url,
            "n1",
            tokio::time::Instant::now() + Duration::from_secs(2),
            None,
        )
        .await
        {
            Err(NotUp::NoAnswer(why)) => why,
            other => panic!("expected no answer, got {other:?}"),
        };
        assert!(
            why.to_lowercase().contains("refused")
                || why.to_lowercase().contains("connect")
                || why.to_lowercase().contains("os error"),
            "the cause is in the reason, not just the request: {why}"
        );
        assert!(
            why != "error sending request",
            "the bare request error is not a reason"
        );
    }

    /// One endpoint, however it is written or which provider names
    /// it: the lease is keyed by host and port, not the spelling.
    #[test]
    fn the_endpoint_identity_is_the_host_whoever_names_it() {
        // Two spellings of one endpoint: case, and a trailing slash.
        let shouted = Command {
            spawn: fixture(),
            run: vec![],
            url: Some("https://Clank.Example.com".into()),
            url_contains: None,
        };
        let command = Command {
            spawn: fixture(),
            run: vec![],
            url: Some("https://clank.example.com/".into()),
            url_contains: None,
        };
        let id = endpoint_identity(&shouted.reservation().unwrap()).unwrap();
        assert_eq!(id, "clank.example.com");
        assert_eq!(
            endpoint_identity(&command.reservation().unwrap()).unwrap(),
            id
        );
        assert_eq!(
            endpoint_identity("https://clank.example.com/some/path").unwrap(),
            id
        );
        assert_eq!(
            endpoint_identity("https://clank.example.com:8443").unwrap(),
            "clank.example.com:8443",
            "a port is part of the endpoint"
        );
        assert!(endpoint_identity("not a url").is_err());
        let home = tempfile::tempdir().unwrap();
        let held = Lease::take(home.path(), &id).unwrap();
        assert!(
            Lease::take(
                home.path(),
                &endpoint_identity(&command.reservation().unwrap()).unwrap()
            )
            .is_err()
        );
        drop(held);
    }

    /// One holder per endpoint, the holder named to the next.
    #[test]
    fn the_lease_names_its_holder() {
        let home = tempfile::tempdir().unwrap();
        let held = Lease::take(home.path(), "clank.example.com").unwrap();
        let why = err_of(Lease::take(home.path(), "clank.example.com"));
        assert!(why.contains("held by"), "{why}");
        assert!(
            why.contains(&format!("pid {}", std::process::id())),
            "{why}"
        );
        assert!(Lease::take(home.path(), "other.example.com").is_ok());
        drop(held);
        assert!(Lease::take(home.path(), "clank.example.com").is_ok());
    }

    fn alive(pid: i32) -> bool {
        rustix::process::Pid::from_raw(pid)
            .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
    }

    async fn pid_from(file: &Path) -> i32 {
        for _ in 0..50 {
            if let Ok(s) = std::fs::read_to_string(file)
                && let Ok(pid) = s.trim().parse()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the child never wrote its pid");
    }

    fn start(provider: Command, grace: u64) -> Start {
        Start {
            provider: std::sync::Arc::new(provider),
            grace: Duration::from_secs(grace),
            abort: tokio::sync::watch::channel(false).1,
            ask: std::sync::Arc::new(crate::dns::Net::default()),
        }
    }

    /// The command provider's child lives as long as the tunnel and
    /// no longer — the whole process group, so a wrapper's forwarding
    /// child goes with it; when the tunnel does not come up, its
    /// stderr is the reason and the child is gone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_command_provider_ends_with_the_tunnel_and_says_why() {
        let home = tempfile::tempdir().unwrap();
        let pidfile = home.path().join("pid");
        let run = |say: &str| {
            vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "echo '{say}' >&2; echo $$ > '{}'; exec sleep 100",
                    pidfile.display()
                ),
            ]
        };
        let (url, _srv) = fake_public("n1", true, false).await;
        let mut up = start(
            Command {
                spawn: fixture(),
                run: run("forwarding {port}"),
                url: Some(url.clone()),
                url_contains: None,
            },
            5,
        );
        let tunnel = Tunnel::up(&mut up, home.path(), 4242, "n1").await.unwrap();
        assert_eq!(tunnel.url, url);
        let pid = pid_from(&pidfile).await;
        assert!(alive(pid));
        tunnel.stop().await;
        assert!(!alive(pid), "the child ends with the tunnel");
        assert!(
            Lease::take(home.path(), &endpoint_identity(&url).unwrap()).is_ok(),
            "the endpoint is released"
        );

        // A wrapper that does not exec: the forwarding child is a
        // grandchild holding the stderr pipe, and stop ends it too —
        // the group, not the one process spawned (codex on 6f60efa).
        std::fs::remove_file(&pidfile).unwrap();
        let grandchild = home.path().join("pid2");
        let mut up = start(
            Command {
                spawn: fixture(),
                run: vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    format!(
                        "echo $$ > '{}'; sleep 100 & echo $! > '{}'; wait",
                        pidfile.display(),
                        grandchild.display()
                    ),
                ],
                url: Some(url.clone()),
                url_contains: None,
            },
            5,
        );
        let tunnel = Tunnel::up(&mut up, home.path(), 4242, "n1").await.unwrap();
        let (pid, pid2) = (pid_from(&pidfile).await, pid_from(&grandchild).await);
        assert!(alive(pid) && alive(pid2));
        let stopping = std::time::Instant::now();
        tunnel.stop().await;
        assert!(
            stopping.elapsed() < Duration::from_secs(4),
            "stop is bounded"
        );
        assert!(!alive(pid), "the wrapper is gone");
        assert!(!alive(pid2), "its forwarding child is gone with it");

        // A wrapper whose forwarding child ignores TERM: the wrapper
        // leaves on TERM, the child does not, and stop ends the
        // group by name rather than taking the leader's exit for
        // the tunnel's (codex on f248156).
        std::fs::remove_file(&pidfile).unwrap();
        std::fs::remove_file(&grandchild).unwrap();
        let mut up = start(
            Command {
                spawn: fixture(),
                run: vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    format!(
                        "echo $$ > '{}'; sh -c 'trap \"\" TERM; echo $$ > \"{}\"; exec sleep 100' & wait",
                        pidfile.display(),
                        grandchild.display()
                    ),
                ],
                url: Some(url.clone()),
                url_contains: None,
            },
            5,
        );
        let tunnel = Tunnel::up(&mut up, home.path(), 4242, "n1").await.unwrap();
        let (pid, pid2) = (pid_from(&pidfile).await, pid_from(&grandchild).await);
        assert!(alive(pid) && alive(pid2));
        let stopping = std::time::Instant::now();
        tunnel.stop().await;
        assert!(
            stopping.elapsed() < Duration::from_secs(5),
            "stop is bounded"
        );
        assert!(!alive(pid), "the wrapper is gone");
        assert!(!alive(pid2), "the TERM-ignoring survivor is ended too");

        // A tunnel that routes but will not carry the live channel:
        // the failure takes the grace, and the child's stderr is the
        // reason's second line.
        std::fs::remove_file(&pidfile).unwrap();
        let (buffered, _srv2) = fake_public("n1", false, true).await;
        let mut up = start(
            Command {
                spawn: fixture(),
                run: run("warming up"),
                url: Some(buffered),
                url_contains: None,
            },
            2,
        );
        let why = err_of(Tunnel::up(&mut up, home.path(), 4242, "n1").await);
        assert!(why.contains("does not carry websockets"), "{why}");
        assert!(why.contains("warming up"), "the child's stderr: {why}");
        let pid = pid_from(&pidfile).await;
        assert!(!alive(pid), "nothing left running");
    }

    /// Counts a live task: up while the guard is held, down when the
    /// task's future is dropped.
    struct Counter(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Counter {
        fn new(count: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Counter(count)
        }
    }
    impl Drop for Counter {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The graceful close stalls, and the connector has already
    /// spawned a detached per-connection task with a nested worker —
    /// exactly the SDK's shape. Nothing aborts those tasks by name;
    /// dropping the owned runtime ends them, and shutdown returns
    /// within its bounds, so the lease is released after the tunnel
    /// is truly gone, not after a handle is dropped (codex on
    /// 22eed48).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_native_close_still_ends_the_whole_connector() {
        let workers = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let building = workers.clone();
        let build = move || -> BoxFuture<'static, anyhow::Result<((), Close)>> {
            let workers = building.clone();
            Box::pin(async move {
                // Detached connection tasks, each spawning a nested
                // worker it never joins — as forward_tunnel does.
                for _ in 0..2 {
                    let count = workers.clone();
                    tokio::spawn(async move {
                        let _guard = Counter::new(count.clone());
                        let inner = count.clone();
                        tokio::spawn(async move {
                            let _guard = Counter::new(inner);
                            std::future::pending::<()>().await;
                        });
                        std::future::pending::<()>().await;
                    });
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                let close: Close = Box::new(|| Box::pin(std::future::pending()));
                Ok(((), close))
            })
        };
        let ((), isolated) = Isolated::start(build).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            workers.load(std::sync::atomic::Ordering::Relaxed) >= 4,
            "the connector's tasks and their nested workers are live"
        );
        let started = std::time::Instant::now();
        isolated.shutdown().await;
        assert!(
            started.elapsed() < CLOSE_BOUND + STOP_BOUND + Duration::from_secs(1),
            "bounded: {:?}",
            started.elapsed()
        );
        assert_eq!(
            workers.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "every task, detached or nested, is gone with the runtime"
        );
    }

    /// A start abandoned mid-connect — the future dropped while the
    /// build is still pending, with a nested worker already spawned
    /// on the owned runtime — tears the runtime and every task down
    /// before returning, so a caller that releases a lease next does
    /// so with nothing left running (codex on c776ad1).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_isolated_start_abandoned_mid_connect_tears_down() {
        let workers = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let building = workers.clone();
        let build = move || -> BoxFuture<'static, anyhow::Result<((), Close)>> {
            let workers = building.clone();
            Box::pin(async move {
                let count = workers.clone();
                tokio::spawn(async move {
                    let _guard = Counter::new(count.clone());
                    let inner = count.clone();
                    tokio::spawn(async move {
                        let _guard = Counter::new(inner);
                        std::future::pending::<()>().await;
                    });
                    std::future::pending::<()>().await;
                });
                tokio::time::sleep(Duration::from_millis(50)).await;
                // The connect never finishes.
                std::future::pending::<()>().await;
                unreachable!()
            })
        };
        let started = std::time::Instant::now();
        // Abandon: the timeout drops the pending `start` future.
        let r = tokio::time::timeout(Duration::from_millis(400), Isolated::start(build)).await;
        assert!(
            r.is_err(),
            "the start never completes; its future is dropped"
        );
        assert!(
            started.elapsed() < CLOSE_BOUND + STOP_BOUND + Duration::from_secs(1),
            "the drop's teardown is bounded: {:?}",
            started.elapsed()
        );
        assert_eq!(
            workers.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the runtime and its nested tasks are gone before the caller proceeds"
        );
    }

    /// A build that fails is surfaced, and its thread is joined.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_isolated_start_that_fails_says_why() {
        let build = || -> BoxFuture<'static, anyhow::Result<((), Close)>> {
            Box::pin(async { anyhow::bail!("no route to host") })
        };
        let why = err_of(Isolated::start(build).await);
        assert!(why.contains("no route to host"), "{why}");
    }

    /// A command that is handed its hostname says it on stderr, and
    /// that is the URL the tunnel came up on — no `url` in the
    /// config at all, so nothing is reserved and the name is leased
    /// once it is known.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_command_without_a_url_reads_it_off_the_child() {
        assert_eq!(
            pick_url(
                "2026-09-15 INF |  https://odd-name.trycloudflare.com  |",
                None
            )
            .as_deref(),
            Some("https://odd-name.trycloudflare.com")
        );
        assert_eq!(
            pick_url("Connect to http://x.localhost.run/ or press ^C", None).as_deref(),
            Some("http://x.localhost.run")
        );
        assert_eq!(pick_url("nothing to see", None), None);
        // A banner before the endpoint: with no selector the first
        // wins, which is the documented protocol; the selector is
        // how an operator says which one is theirs.
        let noisy =
            "docs at https://help.example.com/tunnels\ntunnel: https://real.trycloudflare.com\n";
        assert_eq!(
            pick_url(noisy, None).as_deref(),
            Some("https://help.example.com/tunnels")
        );
        assert_eq!(
            pick_url(noisy, Some("trycloudflare.com")).as_deref(),
            Some("https://real.trycloudflare.com"),
            "the selector picks the endpoint out of the noise"
        );

        let home = tempfile::tempdir().unwrap();
        let (url, _srv) = fake_public("n1", true, false).await;
        let provider = Command {
            spawn: fixture(),
            run: vec![
                "sh".to_string(),
                "-c".to_string(),
                format!("sleep 0.3; echo 'tunnel ready at {url}' >&2; exec sleep 100"),
            ],
            url: None,
            url_contains: None,
        };
        assert!(
            provider.reservation().is_none(),
            "an allocated endpoint claims nothing up front"
        );
        let mut up = Start {
            provider: std::sync::Arc::new(provider),
            grace: Duration::from_secs(8),
            abort: tokio::sync::watch::channel(false).1,
            ask: std::sync::Arc::new(crate::dns::Net::default()),
        };
        let tunnel = Tunnel::up(&mut up, home.path(), 4242, "n1").await.unwrap();
        assert_eq!(tunnel.url, url, "the URL is the child's, not the config's");
        assert!(
            Lease::take(home.path(), &endpoint_identity(&url).unwrap()).is_err(),
            "leased under the name it reported"
        );
        tunnel.stop().await;
        assert!(Lease::take(home.path(), &endpoint_identity(&url).unwrap()).is_ok());
    }

    /// The endpoint may be announced on STDOUT — the ssh services
    /// do — and a help URL printed before it is not the endpoint.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_endpoint_announced_on_stdout_is_found_and_selected() {
        let home = tempfile::tempdir().unwrap();
        let (url, _srv) = fake_public("n1", true, false).await;
        let provider = Command {
            spawn: fixture(),
            run: vec![
                "sh".to_string(),
                "-c".to_string(),
                // A banner first, on stdout, then the real one.
                format!(
                    "echo 'see https://help.example.com/docs'; sleep 0.2; echo 'forwarding {url}'; exec sleep 100"
                ),
            ],
            url: None,
            url_contains: Some(url.strip_prefix("http://").unwrap_or(&url).to_string()),
        };
        let mut up = Start {
            provider: std::sync::Arc::new(provider),
            grace: Duration::from_secs(8),
            abort: tokio::sync::watch::channel(false).1,
            ask: std::sync::Arc::new(crate::dns::Net::default()),
        };
        let tunnel = Tunnel::up(&mut up, home.path(), 4242, "n1").await.unwrap();
        assert_eq!(
            tunnel.url, url,
            "the selected announcement, not the banner and not stderr"
        );
        tunnel.stop().await;
    }

    /// A start ABANDONED while the child has yet to announce gets
    /// the same owned teardown as one that runs out of time: the
    /// whole group, wrapper and forwarding child alike.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_abandoned_discovery_ends_the_whole_group() {
        let home = tempfile::tempdir().unwrap();
        let pidfile = home.path().join("pid");
        let grandchild = home.path().join("pid2");
        let provider = Command {
            spawn: fixture(),
            run: vec![
                "sh".to_string(),
                "-c".to_string(),
                // A wrapper that does not exec, with a forwarding
                // child of its own — and neither ever says a URL.
                format!(
                    "echo $$ > '{}'; sleep 100 & echo $! > '{}'; wait",
                    pidfile.display(),
                    grandchild.display()
                ),
            ],
            url: None,
            url_contains: None,
        };
        let (abort, abandoned) = tokio::sync::watch::channel(false);
        let mut up = Start {
            provider: std::sync::Arc::new(provider),
            grace: Duration::from_secs(30),
            abort: abandoned,
            ask: std::sync::Arc::new(crate::dns::Net::default()),
        };
        let home2 = home.path().to_path_buf();
        let starting =
            tokio::spawn(async move { err_of(Tunnel::up(&mut up, &home2, 4242, "n1").await) });
        let (pid, pid2) = (pid_from(&pidfile).await, pid_from(&grandchild).await);
        assert!(alive(pid) && alive(pid2), "both are up");

        // Quit while it is still waiting for the announcement.
        let _ = abort.send(true);
        let why = tokio::time::timeout(Duration::from_secs(8), starting)
            .await
            .expect("the abandoned start returns")
            .unwrap();
        assert!(why.contains("abandoned"), "{why}");
        let gone = std::time::Instant::now() + Duration::from_secs(3);
        while (alive(pid) || alive(pid2)) && std::time::Instant::now() < gone {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive(pid), "the wrapper is gone");
        assert!(!alive(pid2), "and its forwarding child with it");
    }

    /// A command that never says a URL fails within the grace, and
    /// leaves nothing running.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_command_that_names_no_url_fails_and_leaves_nothing() {
        let home = tempfile::tempdir().unwrap();
        let pidfile = home.path().join("pid");
        let provider = Command {
            spawn: fixture(),
            run: vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "echo 'could not reach the service' >&2; echo $$ > '{}'; exec sleep 100",
                    pidfile.display()
                ),
            ],
            url: None,
            url_contains: None,
        };
        let mut up = Start {
            provider: std::sync::Arc::new(provider),
            grace: Duration::from_secs(2),
            abort: tokio::sync::watch::channel(false).1,
            ask: std::sync::Arc::new(crate::dns::Net::default()),
        };
        let started = std::time::Instant::now();
        let why = err_of(Tunnel::up(&mut up, home.path(), 4242, "n1").await);
        assert!(
            why.contains("printed no URL") || why.contains("did not come up"),
            "{why}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "bounded by the grace"
        );
        let pid = pid_from(&pidfile).await;
        assert!(!alive(pid), "nothing left running");
    }

    /// The recipe the refusal tells you to paste has to WORK, and the
    /// first one did not. `Command` waits for a whitespace-delimited
    /// URL on the child's output, and ngrok's agent writes its
    /// endpoint to its own terminal UI rather than to stdout, so a
    /// recipe without a `url` waits for a line that never comes and
    /// times out on a tunnel that came up fine (codex on 65e3359).
    ///
    /// Checked by PARSING the advertised text, so the message and the
    /// contract cannot drift: a recipe edited into something the
    /// provider refuses fails here.
    #[test]
    fn the_advertised_ngrok_recipe_meets_the_command_contract() {
        // Every `"tunnel": { … }` block the refusal offers, lifted out
        // of the prose it is embedded in.
        let recipes: Vec<String> = NGROK_RETIRED
            .match_indices("\"tunnel\":")
            .map(|(at, _)| {
                let from = NGROK_RETIRED[at..].find('{').expect("a block") + at;
                let mut depth = 0i32;
                let mut end = from;
                for (i, c) in NGROK_RETIRED[from..].char_indices() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = from + i + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                NGROK_RETIRED[from..end].to_string()
            })
            .collect();
        assert_eq!(recipes.len(), 2, "both replacements are offered");

        for r in &recipes {
            let section: TunnelSection =
                serde_json::from_str(r).unwrap_or_else(|e| panic!("`{r}` does not parse: {e}"));
            match section {
                // The accountless one configures nothing by design.
                TunnelSection::Quick => {}
                TunnelSection::Command { run, url, .. } => {
                    let url = url.expect(
                        "the command recipe must CLAIM its endpoint: ngrok's agent does not \
                         print one, so clank would wait for a line that never comes",
                    );
                    assert!(
                        endpoint_identity(&url).is_ok(),
                        "the claimed endpoint is a URL clank can lease: {url}"
                    );
                    // The child is told the same endpoint, or it would
                    // serve a different one than clank leased.
                    assert!(
                        run.iter().any(|a| a == &url),
                        "the run line names the same endpoint: {run:?} vs {url}"
                    );
                    assert!(
                        run.iter().any(|a| a == "{port}"),
                        "and the port clank bound: {run:?}"
                    );
                }
                other => panic!("the refusal offers something unusable: {other:?}"),
            }
        }
    }

    /// The provider comes from the user config, and a retired one is
    /// refused at USE rather than at parse — the roster and team
    /// commands read this same file.
    #[test]
    fn the_config_names_the_provider_and_a_retired_one_is_refused() {
        let section: TunnelSection =
            serde_json::from_str(r#"{"provider":"ngrok","domain":"clank.ngrok.app"}"#).unwrap();
        assert_eq!(
            section,
            TunnelSection::Ngrok {
                domain: "clank.ngrok.app".into()
            }
        );
        let section: TunnelSection = serde_json::from_str(
            r#"{"provider":"command","run":["cloudflared","--url","http://localhost:{port}"],"url":"https://c.example.com/"}"#,
        )
        .unwrap();
        assert!(matches!(
            section,
            TunnelSection::Command { url: Some(_), .. }
        ));
        // No `url`: the child will say it.
        let section: TunnelSection = serde_json::from_str(
            r#"{"provider":"command","run":["ssh","-R","80:localhost:{port}","nokey@localhost.run"]}"#,
        )
        .unwrap();
        assert!(matches!(section, TunnelSection::Command { url: None, .. }));
        // The accountless one needs nothing else at all.
        let section: TunnelSection = serde_json::from_str(r#"{"provider":"quick"}"#).unwrap();
        assert_eq!(section, TunnelSection::Quick);
        assert!(Quick.reservation().is_none());

        let home = tempfile::tempdir().unwrap();
        assert!(configured(Some(home.path()), fixture()).unwrap().is_none());
        let write = |tunnel: TunnelSection| {
            let mut cfg = crate::door::read_user_config(home.path()).unwrap();
            let mut remote: crate::config::RemoteSection = cfg
                .get("remote")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .unwrap()
                .unwrap_or_default();
            remote.tunnel = Some(tunnel);
            cfg.insert("remote".into(), serde_json::to_value(remote).unwrap());
            crate::door::write_typed_config(&home.path().join(".clank/config.json"), &cfg).unwrap();
        };
        write(TunnelSection::Command {
            run: vec!["true".into()],
            url: Some("https://c.example.com".into()),
            url_contains: None,
        });
        let (p, grace) = configured(Some(home.path()), fixture()).unwrap().unwrap();
        assert_eq!(p.reservation().as_deref(), Some("https://c.example.com"));
        assert_eq!(grace, TUNNEL_GRACE);

        // A config still naming ngrok PARSES — it has to, since the
        // roster and team commands read this same file — and is
        // refused at USE, with both replacements to paste.
        write(TunnelSection::Ngrok {
            domain: "clank.ngrok.app".into(),
        });
        let why = err_of(configured(Some(home.path()), fixture()));
        assert!(why.contains("quick"), "the accountless one: {why}");
        assert!(
            why.contains("ngrok\", \"http"),
            "or ngrok's own agent: {why}"
        );
        // The rest of the file is still readable, which is the whole
        // reason the variant stays in the schema.
        let cfg = crate::door::read_user_config(home.path()).unwrap();
        assert!(cfg.contains_key("remote"), "the config still parses");
    }
}
