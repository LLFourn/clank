use std::sync::Arc;

use clank_core::{AgentLabel, wait::WaitItem};
use tokio::sync::mpsc::{UnboundedSender, error::SendError};

/// Provenance determines whether a source belongs to an author or one invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SourceOrigin {
    Config,
    Cli,
}

/// Custody is carried from the append decision, never inferred by the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Durability {
    Logged,
    Transient,
    /// Not logged because this process has seen a newer clank installed
    /// and logs nothing. Unlike a transient it is not presented either:
    /// the process that follows reads the event again and presents it
    /// once, from its log.
    Refused,
}

pub(crate) type Emission = (WaitItem, Durability);

/// Where a source is in its run, as its host last saw
/// it. Times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Lifecycle {
    /// Another host holds the source's lease; this one follows its log.
    Following,
    /// The previous run's process group has not been confirmed gone, so
    /// no new run starts.
    Settling {
        why: String,
    },
    Running {
        pid: u32,
        since: u64,
    },
    /// Its supervisor ended and will not start it again until the
    /// monitor next hosts it.
    Stopped {
        why: String,
    },
    /// A github watch polling, as of its last attempt.
    Polling(crate::cli::github::progress::PollRecord),
    /// Failed `failures` times in a row, and waiting until `at` to be
    /// started again.
    Retrying {
        failures: u32,
        /// How its last run ended, as `its last run …` finishes.
        last_run: String,
        at: u64,
    },
    /// An older monitor's account of a restart delay. No longer
    /// reported; read so such an account still shows.
    BackingOff {
        until: u64,
        failures: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

type Report = Arc<dyn Fn(&str, Lifecycle) + Send + Sync>;

/// What a reporting sink tells its host: whose source, its storage key,
/// the instance of the task that reported, and the state.
pub(crate) type LifecycleReport = (crate::cli::watch_store::Producer, String, u64, Lifecycle);

/// Success means the delivery owner's queue already holds the emission.
/// Metadata transformations run within the send, with no private buffer or task.
/// A host that publishes its producers' state also hears each source's
/// [`Lifecycle`] through it, by the source's storage key.
#[derive(Clone)]
pub(crate) struct EmissionSink {
    send: Arc<dyn Fn(Emission) -> Result<(), SendError<Emission>> + Send + Sync>,
    report: Option<Report>,
}

#[allow(
    clippy::result_large_err,
    reason = "the error is tokio's SendError, handing the unsent emission back"
)]
impl EmissionSink {
    #[cfg(test)]
    pub(crate) fn for_owner(
        tx: UnboundedSender<(crate::cli::watch_store::Stream, Emission)>,
        owner: crate::cli::watch_store::Stream,
    ) -> Self {
        Self::routed(tx, move |_| owner.clone())
    }
    pub(crate) fn routed(
        tx: UnboundedSender<(crate::cli::watch_store::Stream, Emission)>,
        owner: impl Fn(&WaitItem) -> crate::cli::watch_store::Stream + Send + Sync + 'static,
    ) -> Self {
        Self {
            send: Arc::new(move |emission| {
                tx.send((owner(&emission.0), emission))
                    .map_err(|e| SendError(e.0.1))
            }),
            report: None,
        }
    }
    #[cfg(test)]
    pub(crate) fn for_author(
        tx: UnboundedSender<(AgentLabel, Emission)>,
        author: AgentLabel,
    ) -> Self {
        Self {
            send: Arc::new(move |emission| {
                tx.send((author.clone(), emission))
                    .map_err(|e| SendError(e.0.1))
            }),
            report: None,
        }
    }

    /// This sink, also telling `tx` each of `author`'s sources' lifecycle,
    /// as instance `instance` of their tasks: a host replaces a task with a
    /// new instance, and knows the old one's late reports by its number.
    pub(crate) fn reporting(
        mut self,
        tx: UnboundedSender<LifecycleReport>,
        author: impl Into<crate::cli::watch_store::Producer>,
        instance: u64,
    ) -> Self {
        let author = author.into();
        self.report = Some(Arc::new(move |key, state| {
            let _ = tx.send((author.clone(), key.to_string(), instance, state));
        }));
        self
    }

    pub(crate) fn map(
        self,
        transform: impl Fn(Emission) -> Emission + Send + Sync + 'static,
    ) -> Self {
        let report = self.report.clone();
        Self {
            send: Arc::new(move |emission| self.send(transform(emission))),
            report,
        }
    }

    pub(crate) fn send(&self, emission: Emission) -> Result<(), SendError<Emission>> {
        (self.send)(emission)
    }

    pub(crate) fn report(&self, key: &str, state: Lifecycle) {
        if let Some(report) = &self.report {
            report(key, state);
        }
    }
}

#[allow(
    clippy::result_large_err,
    reason = "the error is tokio's SendError, handing the unsent emission back"
)]
impl From<UnboundedSender<Emission>> for EmissionSink {
    fn from(tx: UnboundedSender<Emission>) -> Self {
        Self {
            send: Arc::new(move |emission| tx.send(emission)),
            report: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emission(id: &str, durability: Durability) -> Emission {
        (
            WaitItem::CommandEvent {
                presentation: None,
                source_cwd: None,
                name: "source".into(),
                id: id.into(),
                event: "source".into(),
                content: id.into(),
                at: None,
                failure: false,
                requires_reply: false,
                reply_route: None,
                selector: None,
            },
            durability,
        )
    }

    #[test]
    fn author_bound_sinks_share_custody_without_sharing_attribution() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let a = AgentLabel::parse("claude").unwrap();
        let b = AgentLabel::parse("codex").unwrap();
        let first = EmissionSink::for_author(tx.clone(), a.clone());
        let second = EmissionSink::for_author(tx, b.clone());
        first.send(emission("a", Durability::Logged)).unwrap();
        second.send(emission("b", Durability::Transient)).unwrap();
        drop(first);
        drop(second);
        let (author, item) = rx.try_recv().unwrap();
        assert_eq!(author, a);
        assert_eq!(item, emission("a", Durability::Logged));
        let (author, item) = rx.try_recv().unwrap();
        assert_eq!(author, b);
        assert_eq!(item, emission("b", Durability::Transient));
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn closed_owners_return_the_rejected_emission() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let local = EmissionSink::from(tx);
        drop(rx);
        assert_eq!(
            local
                .send(emission("local", Durability::Transient))
                .unwrap_err()
                .0,
            emission("local", Durability::Transient)
        );
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let hosted = EmissionSink::for_author(tx, AgentLabel::parse("codex").unwrap());
        drop(rx);
        assert_eq!(
            hosted
                .send(emission("hosted", Durability::Logged))
                .unwrap_err()
                .0,
            emission("hosted", Durability::Logged)
        );
    }
}

/// What a client is owed from its author's source logs.
///
/// Read at monitor admission and side-effect-free peek. The producers may
/// have run before this client arrived, and it has been shown none of that work. Forwarding only what comes next would drop the
/// backlog at exactly the moment an agent comes back.
///
/// The rows come from the durable log rather than from anything the
/// monitor remembers, so an ack made by the agent — or by an earlier
/// incarnation of it — is what retires a row, and nothing here can
/// re-present one that was handled. A source whose sidecar `sidecars`
/// finds held is unavailable: none of its rows are owed this pass.
pub(crate) fn owed_from_sources(
    repo: &std::path::Path,
    author: &AgentLabel,
    sources: &[(
        clank_core::agent_config::WaitEventSource,
        crate::cli::event_source::SourceOrigin,
    )],
    shown: &mut std::collections::HashSet<(String, u64, String)>,
    sidecars: &crate::cli::github::log::Sidecars,
) -> Vec<WaitItem> {
    use crate::cli::github::log::Tried;
    use clank_core::agent_config::WaitEventSource;

    let events_dir = crate::agent_store::agents_root(repo)
        .join(author.as_str())
        .join("events");
    let mut owed = crate::cli::watch_store::owed(repo, author, shown, sidecars);
    if !events_dir.is_dir() {
        return owed;
    }
    // A displaced declaration ingests nothing new, but what its log already
    // holds is still the agent's to handle.
    let displaced: Vec<_> = crate::cli::watch_store::displaced_declarations(repo, author)
        .into_iter()
        .map(|source| (source, crate::cli::event_source::SourceOrigin::Config))
        .collect();
    for (source, origin) in sources.iter().chain(&displaced) {
        // Invocation WALs use a separate resolved key and must never borrow
        // the configured source's backlog just because their names match.
        if *origin != crate::cli::event_source::SourceOrigin::Config {
            continue;
        }
        let (key, prompt) = match &source {
            WaitEventSource::Command(c) => (c.source_key(), None),
            WaitEventSource::Timer(_) => continue,
            WaitEventSource::Github(g) => (
                crate::cli::github::supervisor::source_key(g),
                g.prompt.clone(),
            ),
        };
        if crate::cli::watch_store::transferred_away(&events_dir, &key) {
            continue;
        }
        if !events_dir.join(format!("{key}.jsonl")).is_file() {
            continue;
        }
        // `read_rows` is the READ-ONLY inspector: the monitor holds the
        // ingest lease for these logs, but a reader must never
        // quarantine one, and admission is a read.
        let Ok(log) = crate::cli::github::log::EventLog::open(&events_dir, &key) else {
            continue;
        };
        // A corrupt or unreadable log is skipped here as it always was
        // (the-purge-protections-return); a contended one is unavailable.
        let Ok(Tried::Ran(Some(read))) = sidecars.read_rows(&log, &key) else {
            continue;
        };
        owed.extend(crate::cli::command_source::owed_from_log(
            read.rows,
            &key,
            prompt.as_deref(),
            shown,
        ));
    }
    owed
}

#[cfg(test)]
mod backlog_tests {
    use super::*;
    #[test]
    fn configured_backlog_is_read_only_and_invocation_scope_cannot_borrow_it() {
        let fixture = crate::cli::wake_receipt::fixtures::Fixture::new();
        let sources = [(
            clank_core::agent_config::WaitEventSource::Command(fixture.source.clone()),
            SourceOrigin::Config,
        )];
        let events = crate::agent_store::agents_root(&fixture.repo)
            .join(fixture.author.as_str())
            .join("events");
        let wal = events.join(format!("{}.jsonl", fixture.key));
        let before = std::fs::read(&wal).unwrap();
        let mut shown = Default::default();
        let owed = owed_from_sources(
            &fixture.repo,
            &fixture.author,
            &sources,
            &mut shown,
            &crate::cli::github::log::Sidecars::waiting(),
        );
        assert_eq!(owed, vec![fixture.item.clone()]);
        assert!(
            owed_from_sources(
                &fixture.repo,
                &fixture.author,
                &sources,
                &mut shown,
                &crate::cli::github::log::Sidecars::waiting()
            )
            .is_empty()
        );
        let invoked = [(sources[0].0.clone(), SourceOrigin::Cli)];
        assert!(
            owed_from_sources(
                &fixture.repo,
                &fixture.author,
                &invoked,
                &mut Default::default(),
                &crate::cli::github::log::Sidecars::waiting(),
            )
            .is_empty()
        );
        assert_eq!(std::fs::read(wal).unwrap(), before);
        assert!(!fixture.rows()[0].acked);
        assert!(!fixture.output.exists());
    }
    #[test]
    fn inspecting_absent_source_custody_creates_no_agent_event_directory() {
        let fixture = crate::cli::wake_receipt::fixtures::Fixture::new();
        let absent = AgentLabel::parse("absent-author").unwrap();
        let dir = crate::agent_store::agents_root(&fixture.repo)
            .join(absent.as_str())
            .join("events");
        let sources = [(
            clank_core::agent_config::WaitEventSource::Command(fixture.source.clone()),
            SourceOrigin::Config,
        )];
        assert!(
            owed_from_sources(
                &fixture.repo,
                &absent,
                &sources,
                &mut Default::default(),
                &crate::cli::github::log::Sidecars::waiting()
            )
            .is_empty()
        );
        assert!(!dir.exists());
    }
}
