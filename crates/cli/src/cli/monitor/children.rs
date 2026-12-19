//! The monitor's watch on each child repository an agent attends
//! (`clank attend --child`).
//!
//! One task per attendance holds a repo-state watcher on the child, the one
//! `clank wait --for` attaches, and looks again only when it hears the
//! child change (I10). A look only reads ([`crate::cli::attend_child::observe`]):
//! the loop decides what it means. It first checks the look is still for
//! the attendance its watch was given for (the same session, the same
//! watch, and this monitor owning the repo), then has what is new written
//! to the agent's inbox off the loop under an authority it can revoke
//! without waiting, and records it only once written and checked again.
//! The write asks that authority, and whether its session still holds the
//! label, only once it holds the agent's message lock, so a clear, a new
//! end, a rebind or the loss of the repo abandons every write that has not
//! begun to append. A watch's identity changes whenever what it waits for
//! does, so a look a stopped watch made, or an old one's write, can neither
//! tell the agent anything nor touch an attendance that replaced its own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clank_core::SessionId;
use clank_core::ids::AgentLabel;
use clank_core::turn_policy::WatchId;

use crate::cli::attend_child::{Observed, Tell, Watched};

/// Which attendance a watch observes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct WatchKey {
    pub(super) author: AgentLabel,
    pub(super) session: SessionId,
    pub(super) watch: WatchId,
}

impl WatchKey {
    pub(super) fn of(watched: &Watched) -> Self {
        WatchKey {
            author: watched.author.clone(),
            session: watched.session.clone(),
            watch: watched.watch,
        }
    }
}

/// What reaches the loop from the children's watches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ChildNews {
    /// A look at the attendance `key` names.
    Saw {
        key: WatchKey,
        observed: Box<Observed>,
    },
    /// What the loop had written for `key`, and whether it was.
    Written {
        key: WatchKey,
        told: Vec<String>,
        ended: bool,
        /// Whether it was written: `Ok(false)` when its authority was
        /// revoked before it could append.
        written: Result<bool, String>,
    },
}

/// One write in flight: what may revoke it, and the newest look that came
/// meanwhile, judged once the write is recorded so nothing is told twice.
struct Write {
    authority: std::sync::Arc<std::sync::atomic::AtomicBool>,
    task: tokio::task::JoinHandle<()>,
    held: Option<Observed>,
}

/// A watch on every attended child, while this monitor owns the repo, and
/// the one write in flight for each.
pub(super) struct Children {
    watching: BTreeMap<WatchKey, tokio::task::JoinHandle<()>>,
    writing: BTreeMap<WatchKey, Write>,
    /// Writes whose authority was revoked, kept until they end: each ends
    /// at its authority check, or with the append it had begun.
    revoked: Vec<tokio::task::JoinHandle<()>>,
    tx: tokio::sync::mpsc::UnboundedSender<ChildNews>,
}

impl ChildNews {
    pub(super) fn key(&self) -> &WatchKey {
        match self {
            ChildNews::Saw { key, .. } | ChildNews::Written { key, .. } => key,
        }
    }
}

impl Children {
    /// Watches that report on the receiver returned beside them.
    pub(super) fn new() -> (Self, tokio::sync::mpsc::UnboundedReceiver<ChildNews>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Children {
                watching: BTreeMap::new(),
                writing: BTreeMap::new(),
                revoked: Vec::new(),
                tx,
            },
            rx,
        )
    }

    /// Watch exactly `wanted`: a watch no longer wanted stops, its write
    /// in flight is revoked, and each new one starts with a look. One that
    /// finished is kept, not started again: its last look is the loop's.
    pub(super) fn track(&mut self, wanted: Vec<Watched>) {
        let wanted: BTreeMap<WatchKey, Watched> =
            wanted.into_iter().map(|w| (WatchKey::of(&w), w)).collect();
        self.revoke(|key| wanted.contains_key(key));
        self.watching.retain(|key, task| {
            let keep = wanted.contains_key(key);
            if !keep {
                task.abort();
            }
            keep
        });
        for (key, w) in wanted {
            if self.watching.contains_key(&key) {
                continue;
            }
            let task = tokio::spawn(watch(key.clone(), w, self.tx.clone()));
            self.watching.insert(key, task);
        }
    }

    /// `observed` back unless `key` has a write in flight, which it then
    /// waits for.
    pub(super) fn hold(&mut self, key: &WatchKey, observed: Observed) -> Option<Observed> {
        match self.writing.get_mut(key) {
            Some(write) => {
                write.held = Some(observed);
                None
            }
            None => Some(observed),
        }
    }

    /// Revoke every write in flight whose watch `standing` no longer
    /// accepts. Never waits: a revoked write sees it at its authority check
    /// and abandons, unless it had passed that check and begun to append,
    /// which then completes as a write made before the revocation.
    pub(super) fn revoke(&mut self, standing: impl Fn(&WatchKey) -> bool) {
        let gone: Vec<WatchKey> = self
            .writing
            .keys()
            .filter(|key| !standing(key))
            .cloned()
            .collect();
        for key in gone {
            if let Some(write) = self.writing.remove(&key) {
                write
                    .authority
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                self.revoked.push(write.task);
            }
        }
        self.revoked.retain(|task| !task.is_finished());
    }

    /// Write what `tell` says to `watched`'s agent in `parent`, off the
    /// loop, which hears how it went. The write appends only if, once it
    /// holds the agent's message lock, it has not been revoked and the
    /// session it was authorized for still holds the label.
    pub(super) fn write(&mut self, parent: &Path, watched: Watched, tell: Tell) {
        let key = WatchKey::of(&watched);
        let authority = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let parent = parent.to_path_buf();
        let tx = self.tx.clone();
        let live = authority.clone();
        let task_key = key.clone();
        let task = tokio::spawn(async move {
            let Tell {
                bodies,
                told,
                ended,
            } = tell;
            let written = tokio::task::spawn_blocking(move || {
                crate::cli::attend_child::write(&parent, &watched, &bodies, || {
                    // The revocation is read last, after the binding's
                    // file read, so it is the answer's very last step.
                    let bound = crate::agent_store::binding(&parent, &watched.author)
                        .ok()
                        .flatten()
                        .is_some_and(|bound| bound.id == watched.session);
                    bound && live.load(std::sync::atomic::Ordering::SeqCst)
                })
                .map_err(|e| format!("{e:#}"))
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let _ = tx.send(ChildNews::Written {
                key: task_key,
                told,
                ended,
                written,
            });
        });
        self.writing.insert(
            key,
            Write {
                authority,
                task,
                held: None,
            },
        );
    }

    /// `key`'s write is over: the look that came meanwhile, if one did.
    pub(super) fn written(&mut self, key: &WatchKey) -> Option<Observed> {
        self.writing.remove(key).and_then(|write| write.held)
    }

    #[cfg(test)]
    pub(super) fn watching(&self) -> usize {
        self.watching.len()
    }

    #[cfg(test)]
    pub(super) fn in_flight(&self) -> usize {
        self.writing.len()
    }

    #[cfg(test)]
    pub(super) fn revoked(&self) -> usize {
        self.revoked.len()
    }
}

impl Drop for Children {
    fn drop(&mut self) {
        self.revoke(|_| false);
        for task in self.watching.values().chain(&self.revoked) {
            task.abort();
        }
    }
}

/// Look at `watched`'s child whenever it changes, and when a start the
/// last look found awaiting its check-in falls due, reporting each look on
/// `heard`, until the watch is lost: its last look says why.
async fn watch(
    key: WatchKey,
    watched: Watched,
    heard: tokio::sync::mpsc::UnboundedSender<ChildNews>,
) {
    let child = PathBuf::from(&watched.target.repo);
    let (tx, rx) = std::sync::mpsc::channel();
    let mut armed = match crate::repo_watch::RepoStateWatcher::attach(&child, tx.clone()) {
        Ok(watcher) => {
            let _ = tx.send(());
            Ok((watcher, crate::cli::wait::Beat::bridge(rx)))
        }
        Err(e) => Err(format!("its watch could not be armed: {e:#}")),
    };
    drop(tx);
    let mut next_due = None;
    loop {
        let lost = match &mut armed {
            Ok((watcher, beat)) => {
                let changed = beat.changed();
                let changed = match next_due {
                    Some(due) => tokio::select! {
                        changed = changed => Some(changed),
                        () = falls_due(due) => None,
                    },
                    None => Some(changed.await),
                };
                changed
                    .and_then(Result::err)
                    .map(|_| crate::cli::wait::watcher_stopped(watcher))
            }
            Err(why) => Some(why.clone()),
        };
        let last = lost.is_some();
        let target = watched.target.clone();
        let observed = tokio::task::spawn_blocking(move || {
            crate::cli::attend_child::observe(&target, lost.as_deref())
        })
        .await;
        match observed {
            Ok(observed) => {
                next_due = observed.next_due;
                let _ = heard.send(ChildNews::Saw {
                    key: key.clone(),
                    observed: Box::new(observed),
                });
            }
            Err(e) => eprintln!("monitor: a look at {} failed: {e}", watched.target.repo),
        }
        if last {
            return;
        }
    }
}

/// Until `due`. A start's deadline is one-shot: the look it wakes judges
/// that start failed, so only another start pending re-arms it.
async fn falls_due(due: std::time::SystemTime) {
    let wait = due
        .duration_since(std::time::SystemTime::now())
        .unwrap_or_default();
    tokio::time::sleep(wait).await;
}
