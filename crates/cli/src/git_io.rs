//! Git introspection for the filesystem-truth model. Narrowly-scoped
//! reads only — never writes. Functions here use `gix` (gitoxide)
//! programmatically; the subprocess + text-parse era is gone.

use std::path::{Path, PathBuf};

use crate::disk_format::parse_feedback_path;
use crate::disk_snapshot::{CommitChanges, CommitEvent, FeedbackBlob, PlanTouch, PlanTouchKind};
use crate::lifecycle::{CommitSha, PlanKey};

#[derive(Debug, thiserror::Error)]
pub enum GitIoError {
    /// A git SUBPROCESS failed (spawn error or nonzero exit) —
    /// constructed ONLY at the subprocess boundary
    /// (`read_git_stdout`). Provenance is carried at construction,
    /// never inferred: spawn failures also have `code: None`, so
    /// code absence cannot distinguish gix from subprocess
    /// (tui-transient-refresh-resilience).
    #[error("git {context}: exit {code:?}: {stderr}")]
    NonZero {
        context: String,
        code: Option<i32>,
        stderr: String,
    },
    /// A gix-backed operation failed. Distinct so no gix failure
    /// ever renders as a subprocess death — "git git status item:
    /// exit None: …" sent a real investigation down the wrong path.
    /// (`detail`, not `source` — thiserror gives `source` chaining
    /// semantics.)
    #[error("gix {context}: {detail}")]
    Gix { context: String, detail: String },
    #[error("git output parse failure ({context}): {detail}")]
    Parse { context: String, detail: String },
}

fn parse_sha(context: &str, s: &str) -> Result<CommitSha, GitIoError> {
    CommitSha::parse(s).map_err(|e| GitIoError::Parse {
        context: context.to_string(),
        detail: e.to_string(),
    })
}

/// Wrap a gix-side failure. EVERY error constructed above the
/// subprocess divider goes through this (or `GitIoError::Gix`
/// directly) — the subprocess shape is reserved for
/// `read_git_stdout` below it.
fn gix_err(context: impl Into<String>, e: impl std::fmt::Display) -> GitIoError {
    GitIoError::Gix {
        context: context.into(),
        detail: e.to_string(),
    }
}

/// An opened repository handle. Wraps `gix` so callers can reuse one
/// open ODB across several reads WITHOUT naming `gix` themselves —
/// this module is the git-access boundary, and the handle is how a fold
/// / status build / log render opens the ODB ONCE and threads it through
/// every read, instead of re-opening (and re-reading pack indexes) per
/// call.
pub struct Repo(gix::Repository);

// Counts `open` calls, for the open-once fitness tests. Thread-local so
// parallel tests don't interfere (each `#[tokio::test]` is current-thread,
// so a fold's `open`s land on the test's thread).
#[cfg(test)]
thread_local! {
    pub static OPEN_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Counts [`Repo::working_tree_dirty`] walks, for the walk-once tests.
    pub static DIRTY_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Open `repo` for reuse across reads. See [`Repo`]. Sets a warm object
/// cache: the fold walk + gated diffs revisit parent trees/commits, so
/// caching makes those re-reads near-free across the handle's lifetime.
pub fn open(repo: &Path) -> Result<Repo, GitIoError> {
    #[cfg(test)]
    OPEN_COUNT.with(|c| c.set(c.get() + 1));
    let mut r = gix::open(repo).map_err(|e| gix_err(format!("open `{}`", repo.display()), e))?;
    r.object_cache_size_if_unset(16 * 1024 * 1024);
    Ok(Repo(r))
}

impl Repo {
    /// HEAD's commit sha (`None` on unborn HEAD) — the [`rev_parse_head`]
    /// read for callers that already hold a handle.
    pub fn head_sha(&self) -> Result<Option<CommitSha>, GitIoError> {
        match self
            .0
            .head()
            .ok()
            .and_then(|head| head.id())
            .map(|id| id.detach())
        {
            None => Ok(None),
            Some(oid) => Ok(Some(parse_sha("head_id", &oid.to_string())?)),
        }
    }

    /// `None` = clean. Computed in-process via gix — no `git` subprocess.
    /// One handle drives a single working-tree status walk plus the
    /// per-path line diffs (no per-read ODB re-open).
    ///
    /// We never write the index back (gix only does so on an explicit
    /// `Outcome::write_changes()`), so this can't trigger the self-wake
    /// the old `--no-optional-locks` shell-out guarded against: a probe
    /// that refreshed `.git/index` would fire the very watcher that drove
    /// the probe.
    pub fn working_tree_dirty(&self) -> Result<Option<DirtyStats>, GitIoError> {
        #[cfg(test)]
        DIRTY_WALKS.with(|c| c.set(c.get() + 1));
        let git = &self.0;

        let workdir = git
            .workdir()
            .ok_or_else(|| gix_err("working_tree_dirty", "bare repo has no working tree"))?
            .to_path_buf();

        let walk = status_walk(git)?;
        if walk.changed.is_empty() && walk.untracked.is_empty() {
            return Ok(None);
        }

        // Line counts mirror `git diff HEAD --shortstat` (display-only; not
        // a gate input). On an unborn HEAD there's no tree to diff against —
        // degrade to 0/0, matching the old shell-out where `git diff HEAD`
        // errored (the untracked count still tells the story). gix's diff
        // algorithm may drift by a line from git's on some changes; that's
        // accepted for a display figure.
        let counts = match git.head_commit().ok().and_then(|c| c.tree().ok()) {
            Some(head_tree) => count_dirty_lines(git, &head_tree, &workdir, &walk.changed),
            None => DirtyLines::default(),
        };

        Ok(Some(DirtyStats {
            insertions: counts.insertions,
            deletions: counts.deletions,
            binary: counts.binary,
            untracked: walk.untracked.len() as u64,
        }))
    }

    /// Is `rel_path`'s worktree copy dirty vs its blob at `commit`? The
    /// one definition shared by the status-derive path
    /// (`FsPlanStateLookup::worktree_status`) and the preview path. The
    /// blob is the source of truth: a worktree file that differs is
    /// `BodyDirty`; a missing worktree file whose blob exists at `commit`
    /// is `PlanFileMissing`; a path absent at `commit` is `Clean`
    /// regardless of the worktree (matching `git diff HEAD`, which ignores
    /// paths not in the commit). Reuses the [`Repo`] handle.
    pub fn plan_body_status(
        &self,
        commit: &CommitSha,
        rel_path: &str,
    ) -> clank_core::vocab::PlanWorktreeStatus {
        use clank_core::vocab::PlanWorktreeStatus;
        let worktree = self
            .0
            .workdir()
            .map(|w| w.join(rel_path))
            .and_then(|abs| std::fs::read(abs).ok());
        match (commit_blob_bytes(&self.0, commit, rel_path), worktree) {
            (Some(b), Some(w)) if b == w => PlanWorktreeStatus::Clean,
            (Some(_), Some(_)) => PlanWorktreeStatus::BodyDirty,
            (Some(_), None) => PlanWorktreeStatus::PlanFileMissing,
            (None, _) => PlanWorktreeStatus::Clean,
        }
    }

    /// The short name of the branch HEAD points to (e.g. `master`), or
    /// `None` when HEAD is detached or unborn. Replaces
    /// `git symbolic-ref --short HEAD` (which exits non-zero when
    /// detached — callers map `None` to their own fallback/error).
    pub fn current_branch(&self) -> Result<Option<String>, GitIoError> {
        match self.0.head_name() {
            Ok(opt) => Ok(opt.map(|name| name.shorten().to_string())),
            Err(e) => Err(gix_err("current_branch", format!("head_name: {e}"))),
        }
    }

    /// The commit's subject line — gix `summary()`, matching git's `%s`
    /// subject folding. Replaces `git log -1 --format=%s <sha>`.
    pub fn commit_subject(&self, sha: &CommitSha) -> Result<String, GitIoError> {
        let oid =
            gix::ObjectId::from_hex(sha.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: "commit_subject".into(),
                detail: format!("oid hex: {e}"),
            })?;
        let commit = self
            .0
            .find_commit(oid)
            .map_err(|e| gix_err("commit_subject", format!("find_commit: {e}")))?;
        let msg = commit
            .message()
            .map_err(|e| gix_err("commit_subject", format!("message: {e}")))?;
        Ok(msg.summary().to_string())
    }

    /// Live HEAD facts for the commit-tag invariant
    /// (`commit-tag-fixup-is-first-class-state`): HEAD's subject + the
    /// plan files its diff touched + repo adoption, packaged as a
    /// [`clank_core::wait::HeadCommit`] for `derive_status`. Returns
    /// `None` when the repo has no HEAD (fresh repo). Errors reading the
    /// subject/diff degrade to empty (no subject) / no touches — the
    /// invariant then simply finds nothing to flag, never a false alarm.
    pub fn head_commit(
        &self,
        state: &crate::repo_state::RepoState,
    ) -> Option<clank_core::wait::HeadCommit> {
        let head = state.head.as_ref()?;
        let subject = self.commit_subject(head).unwrap_or_default();
        let from = self.parent_of(head).ok().flatten();
        let touched = self
            .commit_events_between(from.as_ref(), head)
            .ok()
            .and_then(|evs| evs.into_iter().last())
            .map(|ev| {
                ev.changes
                    .plan_touches
                    .into_iter()
                    .map(|t| t.plan)
                    .collect()
            })
            .unwrap_or_default();
        let merge = self.commit_parent_count(head).is_ok_and(|n| n > 1);
        Some(clank_core::wait::HeadCommit {
            sha: head.clone(),
            subject,
            touched,
            adopted: state.fold.adopted,
            merge,
        })
    }

    /// The commit's message EXACTLY as stored, as BYTES.
    ///
    /// Git messages are bytes, not UTF-8, and a lossy conversion here
    /// would rewrite invalid sequences to U+FFFD — silently altering
    /// the message of a commit whose whole point is being unchanged
    /// (codex on acff986). `Vec<u8>` also keeps the backend out of the
    /// caller's type, which naming a gix `BString` would not.
    pub fn commit_message_raw(&self, sha: &CommitSha) -> Result<Vec<u8>, GitIoError> {
        let oid =
            gix::ObjectId::from_hex(sha.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: "commit_message_raw".into(),
                detail: format!("oid hex: {e}"),
            })?;
        let commit = self
            .0
            .find_commit(oid)
            .map_err(|e| gix_err("commit_message_raw", format!("find_commit: {e}")))?;
        let raw = commit
            .message_raw()
            .map_err(|e| gix_err("commit_message_raw", format!("message_raw: {e}")))?;
        Ok(raw.to_vec())
    }

    /// The commit's body (`%b`) — everything after the subject and its
    /// blank line, or `""` if none. Replaces `git log -1 --format=%b
    /// <sha>`.
    pub fn commit_body(&self, sha: &CommitSha) -> Result<String, GitIoError> {
        let oid =
            gix::ObjectId::from_hex(sha.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: "commit_body".into(),
                detail: format!("oid hex: {e}"),
            })?;
        let commit = self
            .0
            .find_commit(oid)
            .map_err(|e| gix_err("commit_body", format!("find_commit: {e}")))?;
        let msg = commit
            .message()
            .map_err(|e| gix_err("commit_body", format!("message: {e}")))?;
        Ok(msg.body().map(|b| b.to_string()).unwrap_or_default())
    }

    /// First parent of the given commit. Returns `Ok(None)` for the
    /// root commit (no parent) or when the commit / repo can't be
    /// opened (preserves the legacy shell-out's lenient semantics —
    /// missing commits map to None, not an error).
    pub fn parent_of(&self, sha: &CommitSha) -> Result<Option<CommitSha>, GitIoError> {
        let parent_opt: Option<gix::ObjectId> = (|| {
            let oid = gix::ObjectId::from_hex(sha.as_str().as_bytes()).ok()?;
            let commit = self.0.find_commit(oid).ok()?;
            commit.parent_ids().next().map(|id| id.detach())
        })();
        match parent_opt {
            None => Ok(None),
            Some(oid) => Ok(Some(parse_sha("parent_of", &oid.to_string())?)),
        }
    }

    /// Handle-based [`first_parent_chain_find_at`] — the fold reuses its
    /// one handle for the checkpoint-ancestry probe.
    pub fn first_parent_chain_find(
        &self,
        tip: &CommitSha,
        candidates: &std::collections::HashSet<CommitSha>,
    ) -> Result<Option<CommitSha>, GitIoError> {
        const CONTEXT: &str = "first_parent_chain_find";
        if candidates.is_empty() {
            return Ok(None);
        }
        let repo = &self.0;
        let mut cursor =
            gix::ObjectId::from_hex(tip.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: CONTEXT.into(),
                detail: format!("tip oid hex: {e}"),
            })?;
        loop {
            let sha = parse_sha(CONTEXT, &cursor.to_string())?;
            if candidates.contains(&sha) {
                return Ok(Some(sha));
            }
            let commit = repo.find_commit(cursor).map_err(|e| GitIoError::Gix {
                context: CONTEXT.into(),
                detail: format!("find_commit: {e}"),
            })?;
            match commit.parent_ids().next() {
                Some(p) => cursor = p.detach(),
                None => return Ok(None),
            }
        }
    }

    /// Handle-based [`commit_events_between_at`] — the fold reuses one
    /// handle across every range walk (warm object cache included).
    pub fn commit_events_between(
        &self,
        base: Option<&CommitSha>,
        tip: &CommitSha,
    ) -> Result<Vec<CommitEvent>, GitIoError> {
        const CONTEXT: &str = "commit_events_between";
        let walk_err = |e: &dyn std::fmt::Display, stage: &str| GitIoError::Gix {
            context: CONTEXT.to_string(),
            detail: format!("{stage}: {e}"),
        };
        let repo = &self.0;

        let tip_oid =
            gix::ObjectId::from_hex(tip.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: CONTEXT.into(),
                detail: format!("tip oid hex: {e}"),
            })?;
        let base_oid = base
            .map(|b| {
                gix::ObjectId::from_hex(b.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                    context: CONTEXT.into(),
                    detail: format!("base oid hex: {e}"),
                })
            })
            .transpose()?;
        if base_oid == Some(tip_oid) {
            return Ok(Vec::new());
        }

        struct RawCommit {
            oid: gix::ObjectId,
            tree: gix::ObjectId,
            first_parent: Option<gix::ObjectId>,
            sha: CommitSha,
            author_ts: i64,
            subject: String,
        }
        let mut builder = repo.rev_walk([tip_oid]).first_parent_only();
        if let Some(b) = base_oid {
            builder = builder.with_hidden([b]);
        }
        let walk = builder.all().map_err(|e| walk_err(&e, "rev_walk"))?;
        let mut raws = Vec::new();
        for info in walk {
            let info = info.map_err(|e| walk_err(&e, "walk iter"))?;
            let commit = info.object().map_err(|e| walk_err(&e, "info.object"))?;
            let author = commit.author().map_err(|e| walk_err(&e, "commit.author"))?;
            let author_ts = author
                .time()
                .map_err(|e| walk_err(&e, "author.time parse"))?
                .seconds;
            let subject = commit
                .message()
                .map_err(|e| walk_err(&e, "commit.message"))?
                .summary()
                .to_string();
            let tree = commit
                .tree_id()
                .map_err(|e| walk_err(&e, "commit.tree_id"))?
                .detach();
            let first_parent = commit.parent_ids().next().map(|p| p.detach());
            let sha = parse_sha(CONTEXT, &info.id.to_string())?;
            raws.push(RawCommit {
                oid: info.id,
                tree,
                first_parent,
                sha,
                author_ts,
                subject,
            });
        }
        // gix walks newest-first; the fold applies oldest-first.
        raws.reverse();

        let mut out = Vec::with_capacity(raws.len());
        // (commit, root tree) of the previously processed commit — in a
        // first-parent walk that IS the next commit's first parent,
        // except across the hidden-`base` boundary.
        let mut prev: Option<(gix::ObjectId, gix::ObjectId)> = None;
        for raw in raws {
            let parent_tree = match raw.first_parent {
                None => None, // root commit: diff against the empty tree
                Some(p) => match prev {
                    Some((prev_oid, prev_tree)) if prev_oid == p => Some(prev_tree),
                    // Walk start (parent hidden behind `base`): one lookup.
                    _ => Some(
                        repo.find_commit(p)
                            .map_err(|e| walk_err(&e, "parent find_commit"))?
                            .tree_id()
                            .map_err(|e| walk_err(&e, "parent tree_id"))?
                            .detach(),
                    ),
                },
            };
            let roots_equal = parent_tree == Some(raw.tree);
            let gate = if roots_equal {
                DiffGate::NoChanges
            } else {
                let parent_clank = match parent_tree {
                    Some(t) => clank_entry_oid(repo, t, CONTEXT)?,
                    None => None,
                };
                let child_clank = clank_entry_oid(repo, raw.tree, CONTEXT)?;
                diff_gate(roots_equal, parent_clank, child_clank)
            };
            let changes = match gate {
                DiffGate::NoChanges => CommitChanges::default(),
                DiffGate::CodeOnly => CommitChanges {
                    has_non_plan_code_changes: true,
                    ..Default::default()
                },
                DiffGate::FullDiff => {
                    let parent = parent_tree
                        .map(|t| {
                            repo.find_tree(t).map_err(|e| GitIoError::Gix {
                                context: CONTEXT.to_string(),
                                detail: format!("parent find_tree: {e}"),
                            })
                        })
                        .transpose()?;
                    let child = repo.find_tree(raw.tree).map_err(|e| GitIoError::Gix {
                        context: CONTEXT.to_string(),
                        detail: format!("find_tree: {e}"),
                    })?;
                    diff_trees_changes(repo, parent.as_ref(), &child, CONTEXT)?
                }
            };
            prev = Some((raw.oid, raw.tree));
            out.push(CommitEvent {
                commit: raw.sha,
                author_ts: raw.author_ts,
                subject: raw.subject,
                changes,
            });
        }
        Ok(out)
    }

    /// All commits along the first-parent chain from the root up to
    /// HEAD, oldest-first. Used for the attribution walk. Each entry
    /// carries the author timestamp (unix seconds) and the commit
    /// subject (first line) via gix's `rev_walk` with
    /// `first_parent_only`.
    ///
    /// We deliberately don't try to bound by an `<intro>..HEAD` range: with
    /// multiple sessions each having their own intro, identifying the
    /// topologically earliest plan_intro requires a separate query. Clank
    /// repos are small enough that walking from the root is cheap and avoids
    /// a correctness footgun.
    /// List a single plan's strippable `.clank/` paths in the tree
    /// at `sha`: `.clank/plans/<stem>.md` (when present) plus, when
    /// `include_finalize` is true, every path under
    /// `.clank/finished/<stem>/`. Sorted. Used by the single-plan
    /// rewrite preview so classification can be tree-based instead of
    /// diff-touch based.
    pub fn tree_plan_paths(
        &self,
        sha: &CommitSha,
        stem: &str,
        include_finalize: bool,
    ) -> Result<Vec<String>, GitIoError> {
        let candidates: Vec<String> = {
            let mut v = vec![crate::init_facts::plan_md_rel(stem)];
            if include_finalize {
                v.push(crate::init_facts::finished_md_rel(stem));
            }
            v
        };
        let paths_opt: Option<Vec<String>> = (|| {
            let oid = gix::ObjectId::from_hex(sha.as_str().as_bytes()).ok()?;
            let tree = self.0.find_commit(oid).ok()?.tree().ok()?;
            let mut found: Vec<String> = candidates
                .into_iter()
                .filter(|path| {
                    tree.lookup_entry_by_path(path)
                        .ok()
                        .flatten()
                        .filter(|e| e.mode().is_blob())
                        .is_some()
                })
                .collect();
            found.sort();
            Some(found)
        })();
        Ok(paths_opt.unwrap_or_default())
    }

    /// List every blob path under `.clank/` in the tree at `sha`.
    /// Returned sorted. Empty when the tree has no `.clank/` paths.
    /// Used by the all-plans rewrite preview to compute strip_paths
    /// from what's actually IN the tree, not what the commit's diff
    /// touched — because every post-intro commit's tree inherits
    /// `.clank/` content from its parent even when the commit's diff
    /// didn't touch `.clank/`.
    pub fn tree_clank_paths(&self, sha: &CommitSha) -> Result<Vec<String>, GitIoError> {
        let paths_opt: Option<Vec<String>> = (|| {
            let oid = gix::ObjectId::from_hex(sha.as_str().as_bytes()).ok()?;
            let tree = self.0.find_commit(oid).ok()?.tree().ok()?;
            let mut recorder = gix::traverse::tree::Recorder::default();
            tree.traverse().breadthfirst(&mut recorder).ok()?;
            let mut paths: Vec<String> = recorder
                .records
                .into_iter()
                .filter(|e| e.mode.is_blob() && e.filepath.starts_with(b".clank/"))
                .map(|e| String::from_utf8_lossy(&e.filepath).into_owned())
                .collect();
            paths.sort();
            Some(paths)
        })();
        Ok(paths_opt.unwrap_or_default())
    }

    /// Number of parents on `sha`. Two or more = merge commit. Errors
    /// if the repo or commit can't be opened.
    pub fn commit_parent_count(&self, sha: &CommitSha) -> Result<usize, GitIoError> {
        let context = format!("commit_parent_count {}", sha.as_str());
        let oid =
            gix::ObjectId::from_hex(sha.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: context.clone(),
                detail: format!("oid hex: {e}"),
            })?;
        let commit = self
            .0
            .find_commit(oid)
            .map_err(|e| gix_err(context, format!("find_commit: {e}")))?;
        Ok(commit.parent_ids().count())
    }

    /// First-parent walk pinned to a specific tip SHA. Unlike
    /// `first_parent_commits` (which walks live HEAD), this anchors to
    /// the caller's snapshot so the resulting range never disagrees
    /// with a value the daemon already projected.
    pub fn first_parent_commits_to(&self, tip: &CommitSha) -> Result<Vec<CommitMeta>, GitIoError> {
        const CONTEXT: &str = "first_parent_commits_to";
        let tip_oid =
            gix::ObjectId::from_hex(tip.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: CONTEXT.into(),
                detail: format!("tip oid hex: {e}"),
            })?;
        first_parent_walk(&self.0, None, tip_oid, CONTEXT)
    }

    /// First-parent commits in `(base, tip]`, oldest first, on this
    /// already-open handle.
    pub fn first_parent_commits_between(
        &self,
        base: &CommitSha,
        tip: &CommitSha,
    ) -> Result<Vec<CommitMeta>, GitIoError> {
        const CONTEXT: &str = "first_parent_commits_between";
        let base_oid =
            gix::ObjectId::from_hex(base.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: CONTEXT.into(),
                detail: format!("base oid hex: {e}"),
            })?;
        let tip_oid =
            gix::ObjectId::from_hex(tip.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: CONTEXT.into(),
                detail: format!("tip oid hex: {e}"),
            })?;
        first_parent_walk(&self.0, Some(base_oid), tip_oid, CONTEXT)
    }

    /// At most `limit` commits from `tip` down its first-parent chain,
    /// newest first. Unlike [`first_parent_commits_to`](Self::first_parent_commits_to),
    /// this stops the revision iterator as soon as the requested page is
    /// full, so its work is independent of history behind that page.
    pub fn first_parent_page_to(
        &self,
        tip: &CommitSha,
        limit: usize,
    ) -> Result<Vec<CommitMeta>, GitIoError> {
        const CONTEXT: &str = "first_parent_page_to";
        if limit == 0 {
            return Ok(Vec::new());
        }
        let tip_oid =
            gix::ObjectId::from_hex(tip.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: CONTEXT.into(),
                detail: format!("tip oid hex: {e}"),
            })?;
        let walk_err = |e: &dyn std::fmt::Display, stage: &str| GitIoError::Gix {
            context: CONTEXT.to_string(),
            detail: format!("{stage}: {e}"),
        };
        let walk = self
            .0
            .rev_walk([tip_oid])
            .first_parent_only()
            .all()
            .map_err(|e| walk_err(&e, "rev_walk"))?;
        let mut out = Vec::with_capacity(limit);
        for info in walk.take(limit) {
            let info = info.map_err(|e| walk_err(&e, "walk iter"))?;
            let commit = info.object().map_err(|e| walk_err(&e, "info.object"))?;
            let author = commit.author().map_err(|e| walk_err(&e, "commit.author"))?;
            let author_ts = author
                .time()
                .map_err(|e| walk_err(&e, "author.time parse"))?
                .seconds;
            let subject = commit
                .message()
                .map_err(|e| walk_err(&e, "commit.message"))?
                .summary()
                .to_string();
            out.push(CommitMeta {
                sha: parse_sha(CONTEXT, &info.id.to_string())?,
                author_ts,
                subject,
            });
        }
        Ok(out)
    }

    /// Structured changes for `sha` against its first parent (or the
    /// empty tree for the root commit), translated into a
    /// `CommitChanges`.
    ///
    /// gix backend via `repo.diff_tree_to_tree` with
    /// `Rewrites::default()` (50% similarity — matches the legacy
    /// `-M` flag). Tree-level entries are filtered out via
    /// `EntryMode::is_no_tree()`; the legacy parser implicitly did
    /// the same by only seeing leaf records from
    /// `diff-tree --name-status`.
    ///
    /// First-parent semantics for merge commits fall out from
    /// `parent_ids().next()` being the first parent (matches the
    /// legacy `-m --first-parent` flag combination).
    pub fn diff_tree_changes(&self, sha: &CommitSha) -> Result<CommitChanges, GitIoError> {
        let context = format!("diff_tree_changes {}", sha.as_str());
        let repo = &self.0;
        let oid =
            gix::ObjectId::from_hex(sha.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: context.clone(),
                detail: format!("oid hex: {e}"),
            })?;
        let commit = repo
            .find_commit(oid)
            .map_err(|e| gix_err(context.clone(), format!("find_commit: {e}")))?;
        let this_tree = commit
            .tree()
            .map_err(|e| gix_err(context.clone(), format!("commit.tree: {e}")))?;
        // First-parent semantics fall out: `parent_ids().next()` IS
        // the first parent for merges. Root commit → no parent →
        // diff against the empty tree (matches legacy `--root`).
        let parent_tree_owned = match commit.parent_ids().next() {
            Some(p) => Some(
                repo.find_commit(p.detach())
                    .map_err(|e| gix_err(context.clone(), format!("parent find_commit: {e}")))?
                    .tree()
                    .map_err(|e| gix_err(context.clone(), format!("parent tree: {e}")))?,
            ),
            None => None,
        };
        diff_trees_changes(repo, parent_tree_owned.as_ref(), &this_tree, &context)
    }

    /// Per-file `+/−` line counts for `sha` vs its FIRST parent (root
    /// → empty tree), display-parity with `git show --numstat`:
    /// renames follow content (git default 50% similarity), binary
    /// files report `None` counts (git prints `-`), and the gix diff
    /// may drift by a line from git's on pathological inputs — an
    /// accepted display figure, same stance as [`working_tree_dirty`].
    pub fn commit_numstat(&self, sha: &CommitSha) -> Result<Vec<FileStat>, GitIoError> {
        let context = format!("commit_numstat {}", sha.as_str());
        let repo = &self.0;
        let oid =
            gix::ObjectId::from_hex(sha.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: context.clone(),
                detail: format!("oid hex: {e}"),
            })?;
        let commit = repo
            .find_commit(oid)
            .map_err(|e| gix_err(context.clone(), format!("find_commit: {e}")))?;
        let this_tree = commit
            .tree()
            .map_err(|e| gix_err(context.clone(), format!("commit.tree: {e}")))?;
        let parent_tree = match commit.parent_ids().next() {
            Some(p) => Some(
                repo.find_commit(p.detach())
                    .map_err(|e| gix_err(context.clone(), format!("parent find_commit: {e}")))?
                    .tree()
                    .map_err(|e| gix_err(context.clone(), format!("parent tree: {e}")))?,
            ),
            None => None,
        };
        let opts =
            gix::diff::Options::default().with_rewrites(Some(gix::diff::Rewrites::default()));
        let raw = repo
            .diff_tree_to_tree(parent_tree.as_ref(), Some(&this_tree), opts)
            .map_err(|e| gix_err(context.clone(), format!("diff_tree_to_tree: {e}")))?;

        use gix::object::tree::diff::ChangeDetached as Ch;
        let mut out = Vec::new();
        for ch in raw {
            // (path, old blob, new blob); trees/submodules skipped.
            let (path, old_id, new_id) = match &ch {
                Ch::Addition {
                    location,
                    entry_mode,
                    id,
                    ..
                } if entry_mode.is_no_tree() => (location.to_string(), None, Some(*id)),
                Ch::Deletion {
                    location,
                    entry_mode,
                    id,
                    ..
                } if entry_mode.is_no_tree() => (location.to_string(), Some(*id), None),
                Ch::Modification {
                    location,
                    entry_mode,
                    previous_id,
                    id,
                    ..
                } if entry_mode.is_no_tree() => {
                    (location.to_string(), Some(*previous_id), Some(*id))
                }
                Ch::Rewrite {
                    location,
                    entry_mode,
                    source_id,
                    id,
                    ..
                } if entry_mode.is_no_tree() => (location.to_string(), Some(*source_id), Some(*id)),
                _ => continue,
            };
            let old = old_id
                .and_then(|id| repo.find_blob(id).ok().map(|b| b.data.clone()))
                .unwrap_or_default();
            let new = new_id
                .and_then(|id| repo.find_blob(id).ok().map(|b| b.data.clone()))
                .unwrap_or_default();
            if is_binary(&old) || is_binary(&new) {
                out.push(FileStat {
                    path,
                    added: None,
                    removed: None,
                });
                continue;
            }
            use gix::diff::blob::{Algorithm, InternedInput, diff_with_slider_heuristics};
            let input = InternedInput::new(old.as_slice(), new.as_slice());
            let diff = diff_with_slider_heuristics(Algorithm::Histogram, &input);
            out.push(FileStat {
                path,
                added: Some(u64::from(diff.count_additions())),
                removed: Some(u64::from(diff.count_removals())),
            });
        }
        // diff_tree_to_tree emits in tree-walk order already; sort by
        // path for a stable display regardless of rename pairing.
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }
}

/// Is this content binary, by git's own rule — a NUL byte within the
/// first [`BINARY_SNIFF`] bytes (`buffer_is_binary`)?
///
/// A heuristic, and deliberately git's: every count clank reports as
/// lines claims to mirror git's, so the two must agree about which
/// files HAVE lines. Both diff paths ask here — the commit numstat,
/// which reports binary as git's `-`, and the worktree's dirty
/// figure, which counts them instead.
///
/// (`.gitattributes` can also declare a path binary with `-diff`.
/// Not consulted: the NUL sniff is what catches the images and
/// executables this exists for.)
fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF).any(|b| *b == 0)
}

/// git's sniff window (`buffer_is_binary`).
const BINARY_SNIFF: usize = 8000;

/// One file's `+/−` counts in a commit ([`Repo::commit_numstat`]).
/// `None` counts = binary (git's `-`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub path: String,
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

/// Standalone [`Repo::commit_numstat`] for one-shot callers.
pub fn commit_numstat_at(repo: &Path, sha: &CommitSha) -> Result<Vec<FileStat>, GitIoError> {
    open(repo)?.commit_numstat(sha)
}

/// Worktree dirt summary: +/− line counts vs HEAD (staged and
/// unstaged together) and the untracked-file count. Untracked lines
/// are NOT folded into the +/− numbers — a diff against HEAD doesn't
/// see them, and pretending otherwise lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct DirtyStats {
    pub insertions: u64,
    pub deletions: u64,
    pub untracked: u64,
    /// Changed paths whose content is BINARY, counted rather than
    /// measured in lines — the +/− numbers above exclude them.
    pub binary: u64,
}

/// `None` = clean. Opens its own handle; prefer [`working_tree_dirty`]
/// when you already hold a [`Repo`].
pub fn working_tree_dirty_at(repo: &Path) -> Result<Option<DirtyStats>, GitIoError> {
    open(repo)?.working_tree_dirty()
}

/// `true` iff the working tree + index are clean — no tracked changes
/// and no untracked files (the `git status --porcelain` empty test the
/// `clank unfinish` / `stash` / `open` / `purge` guards used).
pub fn working_tree_clean(repo: &Path) -> Result<bool, GitIoError> {
    Ok(working_tree_status(repo)?.is_clean())
}

/// The structured working-tree status, so callers can apply their own
/// policy (e.g. `rewrite` ignores untracked `.clank/` scratch). Replaces
/// parsing `git status --porcelain` lines. `changed` is the tracked
/// paths differing from HEAD (staged + unstaged), sorted; `untracked`
/// is the untracked file paths.
pub struct WorkingTreeStatus {
    pub changed: Vec<String>,
    pub untracked: Vec<String>,
}

impl WorkingTreeStatus {
    pub fn is_clean(&self) -> bool {
        self.changed.is_empty() && self.untracked.is_empty()
    }
}

/// Structured `git status` via gix. Opens its own handle.
pub fn working_tree_status(repo: &Path) -> Result<WorkingTreeStatus, GitIoError> {
    let h = open(repo)?;
    let w = status_walk(&h.0)?;
    Ok(WorkingTreeStatus {
        changed: w.changed.into_iter().collect(),
        untracked: w.untracked,
    })
}

/// Every dirty path — tracked changes plus untracked files — sorted.
/// Opens its own handle. For guards that show WHAT is dirty (e.g.
/// `clank unfinish`'s clean-worktree check).
pub fn working_tree_dirty_paths(repo: &Path) -> Result<Vec<String>, GitIoError> {
    let s = working_tree_status(repo)?;
    let mut paths = s.changed;
    paths.extend(s.untracked);
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// A git-accurate path-ignore checker for the status watch filter.
/// Built from `Repository::excludes` — the SAME exclude machinery
/// `git status` uses — so it honors NESTED `.gitignore` files (plus
/// `.git/info/exclude` and `core.excludesFile`), unlike a single
/// root-level matcher. Built once per watch session and queried per
/// path; the stack caches per-directory ignore state, so a burst of
/// events in one directory (e.g. a churning `build/`) is cheap after the
/// first descent.
pub struct PathIgnore {
    repo: gix::Repository,
    stack: gix::worktree::Stack,
}

/// Open a [`PathIgnore`] over `repo`'s working tree. Reads `.gitignore`
/// from the worktree (like `git status`); the index is read once for the
/// skip-worktree fallback (a stale index doesn't affect a live wake
/// filter, which errs toward waking).
pub fn open_ignore(repo: &Path) -> Result<PathIgnore, GitIoError> {
    let r = gix::open(repo).map_err(|e| gix_err(format!("open `{}`", repo.display()), e))?;
    let index = r
        .index_or_empty()
        .map_err(|e| gix_err("open index for excludes", e))?;
    let stack = r
        .excludes(
            &index,
            None,
            gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        )
        .map_err(|e| gix_err("build exclude stack", e))?
        .detach();
    Ok(PathIgnore { repo: r, stack })
}

impl PathIgnore {
    /// True if the repo-root-relative `rela` is git-ignored. `is_dir`
    /// reflects the entry kind. An undecidable path (lookup error) errs
    /// toward NOT ignored, so the watch filter wakes — safe, never
    /// silently stale.
    pub fn is_ignored(&mut self, rela: &Path, is_dir: bool) -> bool {
        let mode = is_dir.then_some(gix::index::entry::Mode::DIR);
        self.stack
            .at_path(rela, mode, &self.repo.objects)
            .map(|platform| platform.is_excluded())
            .unwrap_or(false)
    }

    /// True if the index as it is on disk now holds `rela`, or anything
    /// under it. An index that cannot be read answers `true`, so the
    /// caller treats the path as a Git input rather than dropping it.
    pub fn is_tracked(&self, rela: &Path) -> bool {
        let Ok(index) = self.repo.index_or_empty() else {
            return true;
        };
        let path = gix::path::to_unix_separators_on_windows(gix::path::into_bstr(rela));
        if index.entry_by_path(path.as_ref()).is_some() {
            return true;
        }
        let mut dir = path.into_owned();
        dir.push(b'/');
        index.prefixed_entries(dir.as_ref()).is_some()
    }
}

/// Files outside the worktree and the git directories that decide what
/// a status walk reports: every configuration file Git would consult for
/// this repo, and the global excludes file, whether or not each exists
/// yet or holds anything.
pub fn status_inputs_elsewhere(repo: &Path) -> Result<Vec<std::path::PathBuf>, GitIoError> {
    let r = gix::open(repo).map_err(|e| gix_err(format!("open `{}`", repo.display()), e))?;
    let config = r.config_snapshot();
    let mut paths = config_sources(&r)?;
    match config.trusted_path("core.excludesFile") {
        Some(Ok(path)) => paths.push(path.into_owned()),
        Some(Err(_)) => {}
        None => {
            if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|d| !d.is_empty())
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")))
            {
                paths.push(dir.join("git").join("ignore"));
            }
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Every configuration file Git would consult: the standard levels, and
/// each file an `include.path` or `includeIf.*.path` names in one of
/// them, followed through the files they name in turn.
///
/// Walked from the files' own text rather than from what the loaded
/// configuration holds: a file that contributes no section — empty,
/// comment-only or missing — leaves no trace there, and its first write
/// can add values or further includes. A conditional include is followed
/// whatever its condition says now, since the condition can turn (a
/// branch switched) without any of these files changing.
fn config_sources(r: &gix::Repository) -> Result<Vec<std::path::PathBuf>, GitIoError> {
    use gix::config::Source;
    let queue: Vec<std::path::PathBuf> = [
        Source::GitInstallation,
        Source::System,
        Source::Git,
        Source::User,
    ]
    .into_iter()
    .filter_map(|source| source.storage_location(&mut |name| std::env::var_os(name)))
    .map(|path| path.into_owned())
    .chain([
        r.common_dir().join("config"),
        r.git_dir().join("config.worktree"),
    ])
    .collect();
    include_closure(queue)
}

/// `roots` and every file their includes name, in turn, whatever their
/// content.
fn include_closure(roots: Vec<std::path::PathBuf>) -> Result<Vec<std::path::PathBuf>, GitIoError> {
    use gix::config::Source;
    // Git's own `MAX_INCLUDE_DEPTH`: past it Git refuses the
    // configuration, so a chain this deep is an error here too.
    const MAX_DEPTH: usize = 10;
    let mut queue: std::collections::VecDeque<(std::path::PathBuf, usize)> =
        roots.into_iter().map(|path| (path, 0)).collect();
    // Breadth first, so a file reached by two routes is followed from the
    // shallower one; a cycle ends where it comes round.
    let mut seen = std::collections::HashSet::new();
    let mut sources = Vec::new();
    while let Some((path, depth)) = queue.pop_front() {
        if !seen.insert(path.clone()) {
            continue;
        }
        sources.push(path.clone());
        let Ok(file) = gix::config::File::from_path_no_includes(path.clone(), Source::Api) else {
            continue;
        };
        for section in file.sections() {
            let header = section.header();
            let name = header.name();
            let includes = (name.eq_ignore_ascii_case(b"include")
                && header.subsection_name().is_none())
                || (name.eq_ignore_ascii_case(b"includeIf") && header.subsection_name().is_some());
            if !includes {
                continue;
            }
            for value in section.values("path") {
                let Some(included) = include_target(&value, &path) else {
                    continue;
                };
                if seen.contains(&included) {
                    continue;
                }
                if depth + 1 > MAX_DEPTH {
                    return Err(gix_err(
                        format!("follow the includes from `{}`", path.display()),
                        format!("exceeded maximum include depth ({MAX_DEPTH})"),
                    ));
                }
                queue.push_back((included, depth + 1));
            }
        }
    }
    Ok(sources)
}

#[cfg(test)]
mod include_tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    /// Git's names are case-insensitive: a mixed-case include and a
    /// mixed-case conditional one are followed, to an empty file and to
    /// a missing one.
    #[test]
    fn mixed_case_includes_are_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let (empty, missing) = (dir.path().join("empty"), dir.path().join("missing"));
        write(&empty, "");
        write(
            &root,
            "[InClUdE]\n\tPaTh = empty\n[INCLUDEIF \"gitdir:/nowhere/\"]\n\tPATH = missing\n",
        );
        let found = include_closure(vec![root.clone()]).unwrap();
        assert!(
            found.contains(&empty) && found.contains(&missing),
            "{found:?}"
        );
    }

    /// An `includeIf` with no condition is not one Git follows.
    #[test]
    fn an_include_if_without_a_condition_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        write(&root, "[includeIf]\n\tpath = other\n");
        assert_eq!(include_closure(vec![root.clone()]).unwrap(), vec![root]);
    }

    /// Nothing is dropped for being many.
    #[test]
    fn a_wide_include_set_is_followed_whole() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let body: String = (0..300)
            .map(|n| format!("[include]\n\tpath = {n}\n"))
            .collect();
        write(&root, &body);
        let found = include_closure(vec![root]).unwrap();
        let missing = (0..300)
            .filter(|n| !found.contains(&dir.path().join(n.to_string())))
            .count();
        assert_eq!(missing, 0, "dropped");
    }

    /// Ten levels of includes are followed, as Git follows them; an
    /// eleventh is an error, said, not a quietly partial set. A cycle is
    /// cut where it comes round.
    #[test]
    fn nesting_past_gits_depth_is_an_error_and_a_cycle_is_cut() {
        let dir = tempfile::tempdir().unwrap();
        let file = |n: usize| dir.path().join(n.to_string());
        let link =
            |from: usize, to: usize| write(&file(from), &format!("[include]\n\tpath = {to}\n"));
        link(0, 1);
        link(1, 0);
        assert_eq!(include_closure(vec![file(0)]).unwrap().len(), 2, "a cycle");
        for n in 1..10 {
            link(n, n + 1);
        }
        assert_eq!(
            include_closure(vec![file(0)]).unwrap().len(),
            11,
            "ten deep"
        );
        link(10, 11);
        let deep = include_closure(vec![file(0)]);
        assert!(
            deep.as_ref()
                .is_err_and(|e| e.to_string().contains("maximum include depth")),
            "{deep:?}"
        );
    }
}

/// Where an include in `from` points, as Git resolves it: `~/` from the
/// home directory, and a relative path from the including file's own
/// directory.
fn include_target(value: &gix::bstr::BStr, from: &Path) -> Option<std::path::PathBuf> {
    let value = gix::path::try_from_bstr(value).ok()?;
    if let Ok(rest) = value.strip_prefix("~") {
        return Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(rest));
    }
    if value.is_absolute() {
        return Some(value.into_owned());
    }
    Some(from.parent()?.join(value))
}

/// The raw working-tree status: tracked paths differing from HEAD
/// (staged + unstaged together) and untracked file paths.
struct WtStatus {
    changed: std::collections::BTreeSet<String>,
    untracked: Vec<String>,
}

/// One status walk yields HEAD↔index (staged) and index↔worktree
/// (unstaged + untracked) changes. `git diff HEAD` is HEAD vs the
/// files on disk, so callers diff each changed TRACKED path's HEAD
/// blob against its worktree content (staged + unstaged together).
/// Untracked paths are kept separate — `git diff HEAD` ignores them.
fn status_walk(git: &gix::Repository) -> Result<WtStatus, GitIoError> {
    use gix::bstr::ByteSlice;
    let mut changed: std::collections::BTreeSet<String> = Default::default();
    let mut untracked: Vec<String> = Vec::new();

    let patterns: Vec<gix::bstr::BString> = Vec::new();
    let iter = git
        .status(gix::progress::Discard)
        .map_err(|e| gix_err("status", e))?
        .into_iter(patterns)
        .map_err(|e| gix_err("status iter", e))?;
    for item in iter {
        match item.map_err(|e| gix_err("status item", e))? {
            gix::status::Item::TreeIndex(change) => {
                changed.insert(change.location().to_str_lossy().into_owned());
            }
            gix::status::Item::IndexWorktree(iw) => {
                use gix::status::index_worktree::iter::Summary;
                match iw.summary() {
                    // NeedsUpdate (stat-only) / ignored — not a real change.
                    None => {}
                    // The dirwalk surfaces untracked entries as `Added`.
                    // gix's `CollapseDirectory` mode collapses an untracked
                    // directory into one `Added` entry even when its whole
                    // subtree holds only further directories (no files) —
                    // but git tracks files, not dirs, so `git status` reports
                    // a directory only when it contains a non-directory entry.
                    // Match git: drop a collapsed directory with no
                    // non-directory descendant; keep everything else.
                    Some(Summary::Added) => {
                        let rela = iw.rela_path().to_str_lossy().into_owned();
                        let disk_kind = match &iw {
                            gix::status::index_worktree::Item::DirectoryContents {
                                entry, ..
                            } => entry.disk_kind,
                            _ => None,
                        };
                        let keep = disk_kind != Some(gix::dir::entry::Kind::Directory)
                            || git
                                .workdir()
                                .is_none_or(|wd| dir_has_nondir_descendant(&wd.join(&rela)));
                        if keep {
                            untracked.push(rela);
                        }
                    }
                    Some(_) => {
                        changed.insert(iw.rela_path().to_str_lossy().into_owned());
                    }
                }
            }
        }
    }
    Ok(WtStatus { changed, untracked })
}

/// Whether `dir` contains any non-directory entry, recursively — git's
/// test for whether a collapsed untracked directory is reported at all.
/// A regular file, symlink, or exotic node (fifo/socket/device) all
/// count as content; only a tree of pure subdirectories does not.
/// Decided by `file_type()` alone: a symlink (even to a directory) is a
/// kept non-directory entry and is NEVER traversed, so the walk can't
/// cycle or escape the worktree. Non-directory entries at each level are
/// checked before recursing, so a directory with content exits early.
fn dir_has_nondir_descendant(dir: &Path) -> bool {
    let Ok(read) = std::fs::read_dir(dir) else {
        // Unreadable (vanished/permissions): treat as content rather than
        // silently dropping — something was there.
        return true;
    };
    let mut subdirs: Vec<std::path::PathBuf> = Vec::new();
    for entry in read.flatten() {
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => subdirs.push(entry.path()),
            // File, symlink, exotic node, or a stat error mid-walk — all
            // count as a non-directory entry (content).
            _ => return true,
        }
    }
    subdirs.iter().any(|sub| dir_has_nondir_descendant(sub))
}

/// Sum inserted/deleted lines across `changed` paths, diffing each
/// path's HEAD blob against its current worktree content (the
/// `git diff HEAD` shape). Renames aren't tracked — best-effort, as
/// the dirty line is display-only.
#[derive(Default)]
struct DirtyLines {
    insertions: u64,
    deletions: u64,
    binary: u64,
}

fn count_dirty_lines(
    git: &gix::Repository,
    head_tree: &gix::Tree<'_>,
    workdir: &Path,
    changed: &std::collections::BTreeSet<String>,
) -> DirtyLines {
    use gix::diff::blob::{Algorithm, InternedInput, diff_with_slider_heuristics};

    let mut out = DirtyLines::default();
    for rel in changed {
        let old: Vec<u8> = head_tree
            .lookup_entry_by_path(rel)
            .ok()
            .flatten()
            .and_then(|e| git.find_blob(e.oid()).ok())
            .map(|b| b.data.clone())
            .unwrap_or_default();
        let new: Vec<u8> = std::fs::read(workdir.join(rel)).unwrap_or_default();
        if old == new {
            continue;
        }
        // A binary file has no lines to count, and counting them
        // anyway is how one uncommitted PNG reads as thousands of
        // changed lines — the diff sees runs of bytes between `\n`s
        // and reports them as content. git excludes these from
        // `--shortstat` for the same reason; clank counts them
        // instead, because "why is my tree enormous" is answered by
        // `1 binary`, not by silence.
        if is_binary(&old) || is_binary(&new) {
            out.binary += 1;
            continue;
        }
        let input = InternedInput::new(old.as_slice(), new.as_slice());
        let diff = diff_with_slider_heuristics(Algorithm::Histogram, &input);
        out.insertions += u64::from(diff.count_additions());
        out.deletions += u64::from(diff.count_removals());
    }
    out
}

/// `rel_path`'s blob bytes at `commit`, or `None` if the commit/path
/// can't be resolved (absent path, bad oid, unreadable object).
fn commit_blob_bytes(git: &gix::Repository, commit: &CommitSha, rel_path: &str) -> Option<Vec<u8>> {
    let oid = gix::ObjectId::from_hex(commit.as_str().as_bytes()).ok()?;
    let tree = git.find_commit(oid).ok()?.tree().ok()?;
    let entry = tree.lookup_entry_by_path(rel_path).ok().flatten()?;
    Some(git.find_blob(entry.oid()).ok()?.data.clone())
}

/// Resolve HEAD to its commit SHA. Returns `Ok(None)` for an empty
/// repo (unborn HEAD) or when the path isn't a git repository.
///
/// gix backend; preserves the legacy shell-out's lenient semantics:
/// reads the HEAD ref's target WITHOUT peeling/validating the
/// pointed-at object exists (matches `git rev-parse HEAD` behavior
/// on a repo with a dangling HEAD ref). Callers handle `None` as
/// "no commits to fold from" / cold cache.
pub fn rev_parse_head(repo: &Path) -> Result<Option<CommitSha>, GitIoError> {
    let oid_opt: Option<gix::ObjectId> = (|| {
        let repo = gix::open(repo).ok()?;
        let head = repo.head().ok()?;
        head.id().map(|id| id.detach())
    })();
    match oid_opt {
        None => Ok(None),
        Some(oid) => Ok(Some(parse_sha("head_id", &oid.to_string())?)),
    }
}

/// Make a gix-returned path absolute. gix yields paths as it
/// discovered them (usually absolute when opened with an absolute
/// repo path); a relative one is resolved against `repo`.
fn absolutize(repo: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        repo.join(p)
    }
}

/// The PER-WORKTREE git directory — `<repo>/.git` for a main
/// checkout, `<common>/worktrees/<id>` for a linked worktree. Use for
/// paths that are per-worktree (HEAD, index, our `clank-rewrite`
/// scratch). NOT for shared paths like `hooks/` — those live in the
/// common dir; use [`common_dir`]. Replaces hardcoded `<repo>/.git`
/// and `git rev-parse --git-path …` for per-worktree paths.
pub fn git_dir(repo: &Path) -> Result<PathBuf, GitIoError> {
    let r = gix::open(repo).map_err(|e| GitIoError::Gix {
        context: "open".into(),
        detail: format!("open: {e}"),
    })?;
    Ok(absolutize(repo, r.git_dir()))
}

/// The SHARED (common) git directory — `<main>/.git`, identical
/// across all linked worktrees. Use for shared paths: `hooks/`,
/// `config`, `info/`. Replaces `git rev-parse --git-path hooks/…`.
pub fn common_dir(repo: &Path) -> Result<PathBuf, GitIoError> {
    let r = gix::open(repo).map_err(|e| GitIoError::Gix {
        context: "open".into(),
        detail: format!("open: {e}"),
    })?;
    Ok(absolutize(repo, r.common_dir()))
}

/// The `post-rewrite` hook git would run for `worktree`, resolved as git
/// does: `core.hooksPath` when set (relative to the worktree's top level,
/// `/dev/null` meaning off), else the common dir's `hooks/`, which linked
/// worktrees share.
pub fn post_rewrite_slot(worktree: &Path) -> Result<crate::post_rewrite::HookSlot, GitIoError> {
    use crate::post_rewrite::HooksDir;
    let r =
        gix::open(worktree).map_err(|e| gix_err(format!("open `{}`", worktree.display()), e))?;
    let top = absolutize(
        worktree,
        r.workdir().ok_or_else(|| GitIoError::Gix {
            context: "hooks".into(),
            detail: format!("`{}` has no work tree", worktree.display()),
        })?,
    );
    let dir = match r.config_snapshot().trusted_path("core.hooksPath") {
        Some(Err(e)) => return Err(gix_err("core.hooksPath", e)),
        Some(Ok(p)) if p.as_ref() == Path::new("/dev/null") => HooksDir::Off,
        Some(Ok(p)) if !p.as_os_str().is_empty() => HooksDir::At(top.join(p)),
        _ => HooksDir::At(absolutize(worktree, r.common_dir()).join("hooks")),
    };
    Ok(crate::post_rewrite::classify(top, dir))
}

/// What upward discovery from a directory found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discovery {
    WorkTree(PathBuf),
    /// A repository without a work tree, at this git dir.
    Bare(PathBuf),
    /// Proven: no repository at the start directory or any parent.
    Absent,
    /// Discovery itself failed: unreadable or malformed git metadata, a
    /// trust refusal, a ceiling.
    Failed(String),
}

/// Upward discovery from `start`, keeping a proven absence apart from a
/// discovery that could not finish.
pub fn discover(start: &Path) -> Discovery {
    match gix::discover(start) {
        Ok(r) => match r.workdir() {
            Some(work) => Discovery::WorkTree(work.to_path_buf()),
            None => Discovery::Bare(r.git_dir().to_path_buf()),
        },
        // gix also reports no repository past a candidate it could not
        // use, worktree pointer or bare git dir alike. Stopping at a
        // filesystem boundary is absence too: git's own discovery stops
        // there, so no git command would find a repository above it.
        Err(gix::discover::Error::Discover(
            e @ (gix::discover::upwards::Error::NoGitRepository { .. }
            | gix::discover::upwards::Error::NoGitRepositoryWithinFs { .. }),
        )) => {
            let limit = match &e {
                gix::discover::upwards::Error::NoGitRepositoryWithinFs { limit, .. } => {
                    Some(limit.as_path())
                }
                _ => None,
            };
            match git_metadata_on_path(start, limit, exists) {
                Ok(None) => Discovery::Absent,
                Ok(Some(found)) => Discovery::Failed(format!(
                    "`{}` looks like git metadata but is not a usable repository",
                    found.display()
                )),
                Err(e) => Discovery::Failed(e),
            }
        }
        Err(e) => Discovery::Failed(e.to_string()),
    }
}

/// Whether `path` exists. Any failure other than not-found is unknown.
fn exists(path: &Path) -> std::io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The first directory on `start`'s path that holds git metadata: a
/// `.git` entry, or a git dir itself. A git dir is three of `HEAD`,
/// `objects`, `refs` and `config`, so a repository missing any one of
/// them still counts, while one stray file of those names does not.
fn git_metadata_on_path(
    start: &Path,
    limit: Option<&Path>,
    exists: impl Fn(&Path) -> std::io::Result<bool>,
) -> Result<Option<PathBuf>, String> {
    let probe = |path: PathBuf| {
        exists(&path).map_err(|e| format!("cannot inspect `{}`: {e}", path.display()))
    };
    for dir in start.ancestors().take_while(|d| Some(*d) != limit) {
        if probe(dir.join(".git"))? {
            return Ok(Some(dir.join(".git")));
        }
        let mut parts = 0;
        for part in ["HEAD", "objects", "refs", "config"] {
            if probe(dir.join(part))? {
                parts += 1;
            }
        }
        if parts >= 3 {
            return Ok(Some(dir.to_path_buf()));
        }
    }
    Ok(None)
}

/// Discover the repository containing `start` — searching UPWARD,
/// like `git rev-parse --show-toplevel` — and return its working-tree
/// root. `Ok(None)` when `start` isn't inside a (non-bare) git repo.
/// Replaces `git rev-parse --show-toplevel`.
pub fn discover_work_dir(start: &Path) -> Result<Option<PathBuf>, GitIoError> {
    match gix::discover(start) {
        Ok(r) => Ok(r.workdir().map(Path::to_path_buf)),
        // Not inside a repo (or unreadable) — the caller decides
        // whether that's an error or a fallback.
        Err(_) => Ok(None),
    }
}

/// Read a git config key as a boolean, honoring git's bool syntax
/// (`true`/`1`/`yes`/`on` → true; `false`/`0`/`no`/`off` → false).
/// `None` when the key is absent (or unparseable). Replaces
/// `git config --get <key>` + a hand-rolled truthiness check.
pub fn config_bool(repo: &Path, key: &str) -> Result<Option<bool>, GitIoError> {
    let r = gix::open(repo).map_err(|e| GitIoError::Gix {
        context: "open".into(),
        detail: format!("open: {e}"),
    })?;
    Ok(r.config_snapshot().boolean(key))
}

/// Resolve a revspec (`HEAD`, a sha, `refs/heads/<b>`, …) to a commit
/// SHA, or `None` if it can't be resolved. Matches `git rev-parse
/// --verify --quiet <rev>` (which exits non-zero + empty on an
/// unresolvable rev). Open/parse failures also fold to `None` — every
/// caller treats "couldn't resolve" uniformly.
pub fn resolve_commit(repo: &Path, rev: &str) -> Option<CommitSha> {
    let r = gix::open(repo).ok()?;
    let id = r.rev_parse_single(rev).ok()?;
    CommitSha::parse(&id.detach().to_string()).ok()
}

/// [`Repo::current_branch`] opening its own handle.
pub fn current_branch_at(repo: &Path) -> Result<Option<String>, GitIoError> {
    open(repo)?.current_branch()
}

/// The full name of the ref HEAD is attached to (`refs/heads/main`),
/// or `None` when HEAD is detached.
pub fn head_binding_at(repo: &Path) -> Result<Option<String>, GitIoError> {
    match open(repo)?.0.head_name() {
        Ok(name) => Ok(name.map(|n| n.as_bstr().to_string())),
        Err(e) => Err(gix_err("head_binding", format!("head_name: {e}"))),
    }
}

/// `sha`'s first parent, or `None` for a root commit.
pub fn first_parent_at(repo: &Path, sha: &str) -> Result<Option<String>, GitIoError> {
    let r = open(repo)?;
    let oid = gix::ObjectId::from_hex(sha.as_bytes()).map_err(|e| GitIoError::Parse {
        context: "first_parent".into(),
        detail: format!("oid hex: {e}"),
    })?;
    let commit =
        r.0.find_commit(oid)
            .map_err(|e| gix_err("first_parent", format!("find_commit: {e}")))?;
    Ok(commit.parent_ids().next().map(|id| id.detach().to_string()))
}

/// A digest of the worktree's index entries (each path, mode, object
/// and stage), or `None` when there is no index: what a caller compares
/// to tell whether anyone staged anything since it last looked. Stat
/// data is left out, because any `git status` rewrites it.
pub fn index_digest_at(repo: &Path) -> Result<Option<String>, GitIoError> {
    let path = git_dir(repo)?.join("index");
    if !path.exists() {
        return Ok(None);
    }
    let index = gix::index::File::at(&path, gix::hash::Kind::Sha1, false, Default::default())
        .map_err(|e| gix_err("index_digest", format!("read `{}`: {e}", path.display())))?;
    let mut hasher = blake3::Hasher::new();
    for entry in index.entries() {
        hasher.update(entry.path(&index));
        hasher.update(&[0]);
        hasher.update(&entry.mode.bits().to_be_bytes());
        hasher.update(entry.id.as_bytes());
        hasher.update(&[entry.stage_raw() as u8]);
    }
    Ok(Some(hasher.finalize().to_hex().to_string()))
}

/// The paths with unmerged (conflict-stage) entries in the worktree's
/// index, sorted. Empty when there is no index.
pub fn unmerged_paths_at(repo: &Path) -> Result<Vec<String>, GitIoError> {
    let path = git_dir(repo)?.join("index");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let index = gix::index::File::at(&path, gix::hash::Kind::Sha1, false, Default::default())
        .map_err(|e| gix_err("unmerged_paths", format!("read `{}`: {e}", path.display())))?;
    let mut paths: Vec<String> = index
        .entries()
        .iter()
        .filter(|e| e.stage_raw() != 0)
        .map(|e| e.path(&index).to_string())
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// The git operation this worktree is in the middle of — a rebase,
/// merge, cherry-pick, revert, bisect or `am` — named for a message, or
/// `None`. A multi-commit cherry-pick or revert that has committed its
/// conflicted step still counts: its sequencer state outlives
/// `CHERRY_PICK_HEAD`.
pub fn operation_in_progress_at(repo: &Path) -> Result<Option<&'static str>, GitIoError> {
    use gix::state::InProgress;
    let r = open(repo)?;
    let named = r.0.state().map(|s| match s {
        InProgress::ApplyMailbox => "git am",
        InProgress::ApplyMailboxRebase | InProgress::Rebase | InProgress::RebaseInteractive => {
            "git rebase"
        }
        InProgress::Bisect => "git bisect",
        InProgress::CherryPick | InProgress::CherryPickSequence => "git cherry-pick",
        InProgress::Merge => "git merge",
        InProgress::Revert | InProgress::RevertSequence => "git revert",
    });
    if named.is_some() {
        return Ok(named);
    }
    Ok(git_dir(repo)?
        .join("sequencer")
        .is_dir()
        .then_some("git cherry-pick or revert"))
}

/// Every non-directory path in the tree `tree_sha`.
pub fn tree_files_at(
    repo: &Path,
    tree_sha: &str,
) -> Result<std::collections::BTreeSet<String>, GitIoError> {
    let r = open(repo)?;
    let oid = gix::ObjectId::from_hex(tree_sha.as_bytes()).map_err(|e| GitIoError::Parse {
        context: "tree_files".into(),
        detail: format!("oid hex: {e}"),
    })?;
    let tree =
        r.0.find_tree(oid)
            .map_err(|e| gix_err("tree_files", format!("find_tree: {e}")))?;
    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse()
        .breadthfirst(&mut recorder)
        .map_err(|e| gix_err("tree_files", format!("traverse: {e}")))?;
    Ok(recorder
        .records
        .into_iter()
        .filter(|e| !e.mode.is_tree())
        .map(|e| String::from_utf8_lossy(&e.filepath).into_owned())
        .collect())
}

impl Repo {
    /// The branch checked out in the MAIN worktree — from a linked
    /// worktree, the base it split from; on the main worktree, HEAD's
    /// own branch. Resolved via gix common-dir topology (a linked
    /// worktree's `git_dir` differs from the shared `common_dir`,
    /// whose parent is the main checkout) rather than `git worktree
    /// list` — the TUI log decoration path stays subprocess-free
    /// (tui-log-branch-decorations). Only the linked case opens a
    /// second handle (the main checkout is a different repo). `None`
    /// when detached, bare, or unresolvable.
    pub fn main_worktree_branch(&self) -> Option<String> {
        if self.0.git_dir() == self.0.common_dir() {
            return self.current_branch().ok().flatten();
        }
        // The common dir arrives UNRESOLVED (`…/.git/worktrees/<wt>/../..`);
        // `Path::parent` is textual, so canonicalize before stepping up
        // to the main checkout.
        let common = std::fs::canonicalize(self.0.common_dir()).ok()?;
        let main_root = common.parent()?;
        current_branch_at(main_root).ok().flatten()
    }

    /// `branch`'s configured upstream as a short remote-tracking name
    /// (`origin/foo`), read from LOCAL config only (the
    /// `branch.<b>.remote` and `branch.<b>.merge` keys) — the offline
    /// half of `git rev-parse --abbrev-ref <b>@{upstream}`. A `.`
    /// remote (same-repo tracking) yields the bare branch name.
    /// `None` when tracking is unset or the merge target isn't a
    /// branch.
    pub fn upstream_short_name(&self, branch: &str) -> Option<String> {
        let cfg = self.0.config_snapshot();
        let remote = cfg
            .string(format!("branch.{branch}.remote").as_str())?
            .to_string();
        let merge = cfg
            .string(format!("branch.{branch}.merge").as_str())?
            .to_string();
        let name = merge.strip_prefix("refs/heads/")?;
        if remote == "." {
            return Some(name.to_string());
        }
        Some(format!("{remote}/{name}"))
    }

    /// Resolve short ref names (`master`, `origin/master`) to the
    /// commits their tips point at, on this handle, skipping names
    /// that don't resolve. Local rev-parse only — no subprocess, no
    /// network (tui-log-branch-decorations).
    pub fn ref_tips(&self, names: &[String]) -> Vec<(String, CommitSha)> {
        names
            .iter()
            .filter_map(|n| {
                let id = self.0.rev_parse_single(n.as_str()).ok()?;
                let sha = CommitSha::parse(&id.detach().to_string()).ok()?;
                Some((n.clone(), sha))
            })
            .collect()
    }

    /// Every real ref tip in the repository, peeled and shortened for
    /// display (`main`, `origin/main`, `v1.2.3`). Broken refs are skipped.
    /// This is one bounded ref-table scan per history read, never one lookup
    /// per commit.
    pub fn all_ref_tips(&self) -> Vec<(String, CommitSha)> {
        let Ok(platform) = self.0.references() else {
            return Vec::new();
        };
        let Ok(iter) = platform.all() else {
            return Vec::new();
        };
        let Ok(iter) = iter.peeled() else {
            return Vec::new();
        };
        let mut out: Vec<(String, CommitSha)> = iter
            .filter_map(|reference| {
                let reference = reference.ok()?;
                let sha = CommitSha::parse(&reference.try_id()?.detach().to_string()).ok()?;
                Some((reference.name().shorten().to_string(), sha))
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

/// Every object a person could still reach in `repo` by name: what HEAD and
/// each ref name, by full name, and every object an entry of their reflogs
/// names, as `<name>@{log}`. A symbolic ref other than HEAD names its
/// target's name, not an object. Nothing unreadable is left out: it is an
/// error.
pub fn named_objects(repo: &Path) -> Result<Vec<(String, String)>, GitIoError> {
    let r = open(repo)?.0;
    let mut out = Vec::new();
    let mut logged = |name: &str, log: Option<gix::refs::file::log::iter::Forward<'_>>| {
        for line in log.into_iter().flatten() {
            let line = line.map_err(|e| gix_err(format!("reading {name}'s reflog"), e))?;
            for id in [line.previous_oid(), line.new_oid()] {
                if !id.is_null() {
                    out.push((format!("{name}@{{log}}"), id.to_string()));
                }
            }
        }
        Ok::<_, GitIoError>(())
    };
    let mut head = r.head().map_err(|e| gix_err("reading HEAD", e))?;
    let mut head_log = head.log_iter();
    logged(
        "HEAD",
        head_log
            .all()
            .map_err(|e| gix_err("opening HEAD's reflog", e))?,
    )?;
    let head_id = head
        .try_peel_to_id()
        .map_err(|e| gix_err("peeling HEAD", e))?;
    let mut refs = Vec::new();
    let platform = r.references().map_err(|e| gix_err("listing refs", e))?;
    for reference in platform.all().map_err(|e| gix_err("listing refs", e))? {
        let reference = reference.map_err(|e| gix_err("reading a ref", e))?;
        let name = reference.name().as_bstr().to_string();
        let target = match reference.target().try_id() {
            Some(id) => id.to_string(),
            None => format!(
                "ref: {}",
                reference
                    .target()
                    .try_name()
                    .map(|n| n.as_bstr().to_string())
                    .unwrap_or_default()
            ),
        };
        let mut log = reference.log_iter();
        logged(
            &name,
            log.all()
                .map_err(|e| gix_err(format!("opening {name}'s reflog"), e))?,
        )?;
        refs.push((name, target));
    }
    if let Some(id) = head_id {
        out.push(("HEAD".into(), id.to_string()));
    }
    out.extend(refs);
    Ok(out)
}

/// [`Repo::commit_subject`] opening its own handle.
pub fn commit_subject_at(repo: &Path, sha: &CommitSha) -> Result<String, GitIoError> {
    open(repo)?.commit_subject(sha)
}

/// [`Repo::head_commit`] opening its own handle.
pub fn head_commit_at(
    repo: &Path,
    state: &crate::repo_state::RepoState,
) -> Option<clank_core::wait::HeadCommit> {
    open(repo).ok()?.head_commit(state)
}

/// [`Repo::commit_body`] opening its own handle.
pub fn commit_body_at(repo: &Path, sha: &CommitSha) -> Result<String, GitIoError> {
    open(repo)?.commit_body(sha)
}

/// [`Repo::commit_message_raw`] opening its own handle.
pub fn commit_message_raw_at(repo: &Path, sha: &CommitSha) -> Result<Vec<u8>, GitIoError> {
    open(repo)?.commit_message_raw(sha)
}

/// All commits reachable from `head`, as a `full-sha -> subject` map
/// — matches `git log --format=%H<TAB>%s <head>` (all ancestors, not
/// first-parent). For batch subject lookups (the html log view).
impl Repo {
    pub fn ancestor_subjects(
        &self,
        head: &CommitSha,
    ) -> Result<std::collections::BTreeMap<String, String>, GitIoError> {
        let err = |stage: &str, e: &dyn std::fmt::Display| {
            gix_err("ancestor_subjects", format!("{stage}: {e}"))
        };
        let tip =
            gix::ObjectId::from_hex(head.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
                context: "ancestor_subjects".into(),
                detail: format!("oid hex: {e}"),
            })?;
        let walk = self
            .0
            .rev_walk([tip])
            .all()
            .map_err(|e| err("rev_walk", &e))?;
        let mut out = std::collections::BTreeMap::new();
        for info in walk {
            let info = info.map_err(|e| err("walk iter", &e))?;
            let commit = info.object().map_err(|e| err("info.object", &e))?;
            let subject = commit
                .message()
                .map_err(|e| err("message", &e))?
                .summary()
                .to_string();
            out.insert(info.id.to_string(), subject);
        }
        Ok(out)
    }
}

/// [`Repo::ancestor_subjects`] opening its own handle.
pub fn ancestor_subjects_at(
    repo: &Path,
    head: &CommitSha,
) -> Result<std::collections::BTreeMap<String, String>, GitIoError> {
    open(repo)?.ancestor_subjects(head)
}

/// Return the blob content at `rel_path` in the tree of `rev`.
/// Preserves trailing whitespace (newlines matter for hashing).
///
/// Errors if the repo can't be opened, the commit/path isn't
/// found, or the entry isn't a blob.
pub fn show_blob(repo: &Path, rev: &CommitSha, rel_path: &Path) -> Result<String, GitIoError> {
    let rev_str = rev.as_str();
    let path_str = rel_path.to_string_lossy();
    let context = format!("show_blob {rev_str}:{path_str}");
    let repo = gix::open(repo).map_err(|e| GitIoError::Gix {
        context: context.clone(),
        detail: format!("open failed: {e}"),
    })?;
    let oid = gix::ObjectId::from_hex(rev_str.as_bytes()).map_err(|e| GitIoError::Parse {
        context: context.clone(),
        detail: format!("rev oid hex: {e}"),
    })?;
    let commit = repo.find_commit(oid).map_err(|e| GitIoError::Gix {
        context: context.clone(),
        detail: format!("find_commit: {e}"),
    })?;
    let tree = commit.tree().map_err(|e| GitIoError::Gix {
        context: context.clone(),
        detail: format!("commit.tree: {e}"),
    })?;
    let entry = tree
        .lookup_entry_by_path(path_str.as_ref())
        .map_err(|e| GitIoError::Gix {
            context: context.clone(),
            detail: format!("lookup_entry_by_path: {e}"),
        })?
        .ok_or_else(|| GitIoError::Gix {
            context: context.clone(),
            detail: format!("path `{path_str}` not in tree at {rev_str}"),
        })?;
    let blob = repo.find_blob(entry.oid()).map_err(|e| GitIoError::Gix {
        context,
        detail: format!("find_blob: {e}"),
    })?;
    Ok(String::from_utf8_lossy(&blob.data).into_owned())
}

/// The raw bytes of the file at `rel` in `sha`'s tree; `Ok(None)` when
/// the tree has nothing at that path. A directory or submodule there is
/// an error, never a file.
pub fn commit_file_at(
    repo: &Path,
    sha: &CommitSha,
    rel: &str,
) -> Result<Option<Vec<u8>>, GitIoError> {
    let context = format!("commit_file {}:{rel}", sha.as_str());
    let r = open(repo)?;
    let oid = gix::ObjectId::from_hex(sha.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
        context: context.clone(),
        detail: format!("oid hex: {e}"),
    })?;
    let tree =
        r.0.find_commit(oid)
            .map_err(|e| gix_err(context.clone(), format!("find_commit: {e}")))?
            .tree()
            .map_err(|e| gix_err(context.clone(), format!("commit.tree: {e}")))?;
    let Some(entry) = tree
        .lookup_entry_by_path(rel)
        .map_err(|e| gix_err(context.clone(), format!("lookup_entry_by_path: {e}")))?
    else {
        return Ok(None);
    };
    let mode = entry.mode();
    if mode.is_tree() || mode.is_commit() {
        return Err(gix_err(context, "not a file"));
    }
    let blob =
        r.0.find_blob(entry.oid())
            .map_err(|e| gix_err(context, format!("find_blob: {e}")))?;
    Ok(Some(blob.data.clone()))
}

/// True iff `ancestor` is reachable from `head` along any parent
/// chain. Used by Phase-2 incremental cache loading to find an
/// ancestor cache to fold-forward from.
///
/// gix backend via `merge_base(a, b) == a` idiom. Disjoint
/// histories (no common ancestor) → `Ok(false)` matching the
/// legacy `git merge-base --is-ancestor` exit-1 case. Other gix
/// errors (object missing, cache failure) propagate.
pub fn is_ancestor(
    repo: &Path,
    ancestor: &CommitSha,
    head: &CommitSha,
) -> Result<bool, GitIoError> {
    let context = format!("is_ancestor {} {}", ancestor.as_str(), head.as_str());
    let repo = gix::open(repo).map_err(|e| GitIoError::Gix {
        context: context.clone(),
        detail: format!("open failed: {e}"),
    })?;
    let ancestor_oid =
        gix::ObjectId::from_hex(ancestor.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
            context: context.clone(),
            detail: format!("ancestor oid hex: {e}"),
        })?;
    let head_oid =
        gix::ObjectId::from_hex(head.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
            context: context.clone(),
            detail: format!("head oid hex: {e}"),
        })?;
    match repo.merge_base(ancestor_oid, head_oid) {
        Ok(id) => Ok(id.detach() == ancestor_oid),
        Err(gix::repository::merge_base::Error::NotFound { .. }) => Ok(false),
        Err(e) => Err(GitIoError::Gix {
            context,
            detail: format!("merge_base: {e}"),
        }),
    }
}

/// Walk first-parent commits and collect `CommitMeta` (sha, author
/// timestamp, subject) oldest-first — matches the legacy
/// `git log --first-parent --reverse --format=%H%x00%at%x00%s`
/// contract.
///
/// gix walks newest-first regardless of `Sorting` choice; this
/// helper does the `.reverse()` at the end so callers consume
/// the timeline chronologically (see sharp edge #8 in the plan).
///
/// `from = Some(oid)` excludes that commit and its ancestors
/// (gix's `with_hidden`, equivalent to `git log from..tip`).
/// `from = None` walks from `tip` all the way back to the root.
fn first_parent_walk(
    repo: &gix::Repository,
    from: Option<gix::ObjectId>,
    tip: gix::ObjectId,
    context: &'static str,
) -> Result<Vec<CommitMeta>, GitIoError> {
    let walk_err = |e: &dyn std::fmt::Display, stage: &str| GitIoError::Gix {
        context: context.to_string(),
        detail: format!("{stage}: {e}"),
    };
    let mut builder = repo.rev_walk([tip]).first_parent_only();
    if let Some(from_oid) = from {
        builder = builder.with_hidden([from_oid]);
    }
    let walk = builder.all().map_err(|e| walk_err(&e, "rev_walk"))?;
    let mut out = Vec::new();
    for info in walk {
        let info = info.map_err(|e| walk_err(&e, "walk iter"))?;
        let commit = info.object().map_err(|e| walk_err(&e, "info.object"))?;
        let author = commit.author().map_err(|e| walk_err(&e, "commit.author"))?;
        let author_ts: i64 = author
            .time()
            .map_err(|e| walk_err(&e, "author.time parse"))?
            .seconds;
        let msg = commit
            .message()
            .map_err(|e| walk_err(&e, "commit.message"))?;
        // `summary()` trims trailing whitespace and folds internal
        // newlines — matches the legacy `git log --format=%s` output
        // (which strips the trailing \n that git stores). Raw
        // `msg.title` retains the trailing newline.
        let subject = msg.summary().to_string();
        let sha = parse_sha(context, &info.id.to_string())?;
        out.push(CommitMeta {
            sha,
            author_ts,
            subject,
        });
    }
    // gix walks newest-first; reverse to match the legacy
    // oldest-first contract every caller depends on.
    out.reverse();
    Ok(out)
}

/// First-parent commits between `base` (exclusive) and `tip`
/// (inclusive), oldest-first.
pub fn first_parent_commits_between(
    repo: &Path,
    base: &CommitSha,
    tip: &CommitSha,
) -> Result<Vec<CommitMeta>, GitIoError> {
    const CONTEXT: &str = "first_parent_commits_between";
    let repo = gix::open(repo).map_err(|e| GitIoError::Gix {
        context: CONTEXT.into(),
        detail: format!("open failed: {e}"),
    })?;
    let base_oid =
        gix::ObjectId::from_hex(base.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
            context: CONTEXT.into(),
            detail: format!("base oid hex: {e}"),
        })?;
    let tip_oid =
        gix::ObjectId::from_hex(tip.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
            context: CONTEXT.into(),
            detail: format!("tip oid hex: {e}"),
        })?;
    first_parent_walk(&repo, Some(base_oid), tip_oid, CONTEXT)
}

/// Merge base of `a` and `b` — `None` when the histories are unrelated.
pub fn merge_base_at(
    repo: &Path,
    a: &CommitSha,
    b: &CommitSha,
) -> Result<Option<CommitSha>, GitIoError> {
    const CONTEXT: &str = "merge_base_at";
    let r = gix::open(repo).map_err(|e| GitIoError::Gix {
        context: CONTEXT.into(),
        detail: format!("open failed: {e}"),
    })?;
    let parse = |sha: &CommitSha| {
        gix::ObjectId::from_hex(sha.as_str().as_bytes()).map_err(|e| GitIoError::Parse {
            context: CONTEXT.into(),
            detail: format!("oid hex: {e}"),
        })
    };
    match r.merge_base(parse(a)?, parse(b)?) {
        Ok(id) => Ok(Some(parse_sha(CONTEXT, &id.detach().to_string())?)),
        Err(gix::repository::merge_base::Error::NotFound { .. }) => Ok(None),
        Err(e) => Err(GitIoError::Gix {
            context: CONTEXT.into(),
            detail: format!("merge_base: {e}"),
        }),
    }
}

/// [`Repo::parent_of`] opening its own handle.
pub fn parent_of_at(repo: &Path, sha: &CommitSha) -> Result<Option<CommitSha>, GitIoError> {
    open(repo)?.parent_of(sha)
}

/// [`Repo::commit_parent_count`] opening its own handle.
pub fn commit_parent_count_at(repo: &Path, sha: &CommitSha) -> Result<usize, GitIoError> {
    open(repo)?.commit_parent_count(sha)
}

/// [`Repo::tree_clank_paths`] opening its own handle.
pub fn tree_clank_paths_at(repo: &Path, sha: &CommitSha) -> Result<Vec<String>, GitIoError> {
    open(repo)?.tree_clank_paths(sha)
}

pub fn first_parent_commits(repo: &Path) -> Result<Vec<CommitMeta>, GitIoError> {
    const CONTEXT: &str = "first_parent_commits";
    let repo = gix::open(repo).map_err(|e| GitIoError::Gix {
        context: CONTEXT.into(),
        detail: format!("open failed: {e}"),
    })?;
    let head_oid = match repo.head().ok().and_then(|h| h.id()) {
        Some(id) => id.detach(),
        None => return Ok(Vec::new()), // unborn HEAD / no commits → empty
    };
    first_parent_walk(&repo, None, head_oid, CONTEXT)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMeta {
    pub sha: CommitSha,
    pub author_ts: i64,
    pub subject: String,
}

/// Per-commit decision in the fold walk, from a one-level
/// comparison of parent vs child root trees. The recursive diff
/// runs only on `FullDiff` commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffGate {
    /// Root trees identical: empty commit, no changes at all.
    NoChanges,
    /// Roots differ but the `.clank` entry OID is unchanged (or
    /// absent on both sides): only non-clank paths changed.
    /// Because a tree entry's OID covers everything beneath it,
    /// entry equality proves nothing under `.clank/` changed.
    CodeOnly,
    /// The `.clank` entry differs: a real diff is required.
    FullDiff,
}

fn diff_gate(
    roots_equal: bool,
    parent_clank: Option<gix::ObjectId>,
    child_clank: Option<gix::ObjectId>,
) -> DiffGate {
    if roots_equal {
        DiffGate::NoChanges
    } else if parent_clank == child_clank {
        DiffGate::CodeOnly
    } else {
        DiffGate::FullDiff
    }
}

/// OID of the top-level `.clank` entry of `tree_id`; `None` when
/// absent (pre-clank history).
fn clank_entry_oid(
    repo: &gix::Repository,
    tree_id: gix::ObjectId,
    context: &str,
) -> Result<Option<gix::ObjectId>, GitIoError> {
    let tree = repo.find_tree(tree_id).map_err(|e| GitIoError::Gix {
        context: context.to_string(),
        detail: format!("find_tree: {e}"),
    })?;
    for entry in tree.iter() {
        let entry = entry.map_err(|e| GitIoError::Parse {
            context: context.to_string(),
            detail: format!("tree entry: {e}"),
        })?;
        if entry.filename() == ".clank" {
            return Ok(Some(entry.oid().to_owned()));
        }
    }
    Ok(None)
}

/// Walk `tip`'s first-parent chain (inclusive of `tip`) and return
/// the first sha present in `candidates` — `None` if the chain
/// reaches the root without a hit.
///
/// This is the fold's notion of ancestry: a checkpoint is only a
/// valid resume point if it sits ON the target's first-parent
/// chain. Graph ancestry (`is_ancestor` via merge-base) is NOT
/// sufficient — a checkpoint written on a side branch that later
/// merges in is a graph ancestor, but resuming from it mixes
/// side-branch folded state with the first-parent walk and
/// duplicates the merge's `.clank` changes (codex 6b1c549).
pub fn first_parent_chain_find_at(
    repo_path: &Path,
    tip: &CommitSha,
    candidates: &std::collections::HashSet<CommitSha>,
) -> Result<Option<CommitSha>, GitIoError> {
    open(repo_path)?.first_parent_chain_find(tip, candidates)
}

/// First-parent `CommitEvent`s between `base` (exclusive; `None` =
/// repo root) and `tip` (inclusive), oldest-first — the fold's
/// event producer.
///
/// One repository open for the whole walk, carrying each commit's
/// root tree forward (it is the next commit's parent tree). Per
/// commit, the root trees are compared one level deep and the
/// recursive diff runs only when the `.clank` entry OID changed —
/// the same tree-entry short-circuit `git log -- .clank` uses for
/// pathspec limiting. Pre-clank history (no `.clank` entry on
/// either side) is near-free, which subsumes "start the fold where
/// `.clank` was introduced".
///
/// Commits where `.clank` DID change get the full-repo diff, not a
/// `.clank`-subtree diff: renames crossing the `.clank` boundary
/// (plan resurrected from outside, plan file moved out) must keep
/// their rename pairing so `CommitChanges` matches
/// `diff_tree_changes` exactly. Such commits are the rare case.
pub fn commit_events_between_at(
    repo_path: &Path,
    base: Option<&CommitSha>,
    tip: &CommitSha,
) -> Result<Vec<CommitEvent>, GitIoError> {
    open(repo_path)?.commit_events_between(base, tip)
}

/// [`Repo::diff_tree_changes`] opening its own handle.
pub fn diff_tree_changes_at(repo: &Path, sha: &CommitSha) -> Result<CommitChanges, GitIoError> {
    open(repo)?.diff_tree_changes(sha)
}

/// Recursive rename-tracking diff of two trees → `CommitChanges`.
/// Shared by `diff_tree_changes` (per-commit reference shape) and
/// `commit_events_between`'s gated full-diff path — one source of
/// truth for diff semantics.
fn diff_trees_changes(
    repo: &gix::Repository,
    parent_tree: Option<&gix::Tree<'_>>,
    this_tree: &gix::Tree<'_>,
    context: &str,
) -> Result<CommitChanges, GitIoError> {
    // Enable rename tracking with the git default 50% similarity
    // (matches legacy `-M` flag). diff_tree_to_tree with `None`
    // for options uses the repo's configured defaults, which may
    // have rewrites=None — so build the Options explicitly.
    let opts = gix::diff::Options::default().with_rewrites(Some(gix::diff::Rewrites::default()));
    let raw_changes = repo
        .diff_tree_to_tree(parent_tree, Some(this_tree), opts)
        .map_err(|e| GitIoError::Gix {
            context: context.to_string(),
            detail: format!("diff_tree_to_tree: {e}"),
        })?;
    let records: Vec<DiffRecord> = raw_changes
        .into_iter()
        .filter_map(diff_record_from_gix_change)
        .collect();
    Ok(apply_diff_records(&records))
}

/// Per-change record extracted from gix's `Change` enum. Mirrors
/// the (status_char, old_path, new_path) tuple the legacy
/// `diff-tree --name-status -M` parser produced — so the domain
/// logic in `apply_diff_records` can stay shape-for-shape
/// identical to the legacy `parse_diff_tree` body.
struct DiffRecord {
    /// 'A' add, 'D' delete, 'M' modify, 'R' rename, 'C' copy.
    status_char: char,
    is_rename: bool,
    old_path: Option<String>,
    new_path: String,
}

fn diff_record_from_gix_change(ch: gix::object::tree::diff::ChangeDetached) -> Option<DiffRecord> {
    use gix::object::tree::diff::ChangeDetached as Ch;
    match ch {
        Ch::Addition {
            location,
            entry_mode,
            ..
        } if entry_mode.is_no_tree() => Some(DiffRecord {
            status_char: 'A',
            is_rename: false,
            old_path: None,
            new_path: String::from_utf8_lossy(&location).into_owned(),
        }),
        Ch::Deletion {
            location,
            entry_mode,
            ..
        } if entry_mode.is_no_tree() => Some(DiffRecord {
            status_char: 'D',
            is_rename: false,
            old_path: None,
            new_path: String::from_utf8_lossy(&location).into_owned(),
        }),
        Ch::Modification {
            location,
            entry_mode,
            ..
        } if entry_mode.is_no_tree() => Some(DiffRecord {
            status_char: 'M',
            is_rename: false,
            old_path: None,
            new_path: String::from_utf8_lossy(&location).into_owned(),
        }),
        Ch::Rewrite {
            location,
            source_location,
            copy,
            entry_mode,
            ..
        } if entry_mode.is_no_tree() => Some(DiffRecord {
            status_char: if copy { 'C' } else { 'R' },
            is_rename: true,
            old_path: Some(String::from_utf8_lossy(&source_location).into_owned()),
            new_path: String::from_utf8_lossy(&location).into_owned(),
        }),
        // Trees only: ignore. The legacy `diff-tree
        // --name-status` parser handled every leaf shape it
        // saw — blobs, symlinks, and submodule commits all
        // appear as leaf records. gix's Change enum surfaces
        // tree-level diffs too, so we filter explicitly via
        // `is_no_tree()` rather than the narrower `is_blob()`
        // (which would silently drop symlinks/submodules under
        // .clank/ from `touched_clank` and `clank_paths_touched`).
        // Codex caught this on a6b7725.
        _ => None,
    }
}

/// Build a `CommitChanges` from per-change records. This is the
/// domain logic that was the body of `parse_diff_tree`; extracted
/// so the gix-backed `diff_tree_changes` and the parser-removal
/// share one source of truth.
fn apply_diff_records(records: &[DiffRecord]) -> CommitChanges {
    let mut plan_touches: Vec<PlanTouch> = Vec::new();
    let mut has_non_plan_code_changes = false;
    let mut clank_paths: Vec<String> = Vec::new();
    let mut clank_paths_touched: Vec<String> = Vec::new();
    let mut touched_clank = false;
    let mut plans_finished_added: std::collections::BTreeSet<PlanKey> = Default::default();

    for record in records {
        let DiffRecord {
            status_char,
            is_rename,
            old_path,
            new_path,
        } = record;
        let status_char = *status_char;
        let is_rename = *is_rename;
        let old_path: Option<&str> = old_path.as_deref();
        let new_path: &str = new_path.as_str();

        let new_rel = PathBuf::from(new_path);
        let old_rel = old_path.map(PathBuf::from);
        // Track every `.clank/`-prefixed DESTINATION path the
        // commit added/modified/renamed into existence. Source of
        // truth for the all-plans purge endpoint's strip_paths.
        // Skip pure deletions: their "new path" is absent from the
        // resulting tree, so there's nothing to strip there.
        let is_pure_delete = status_char == 'D' && !is_rename;
        if new_rel.starts_with(".clank") && !is_pure_delete {
            clank_paths.push(new_path.to_string());
        }
        // Track whether the commit touched ANY `.clank/` path on
        // either side (including pure deletes and renames out of
        // `.clank/`). The all-plans classifier uses this to make
        // a delete-only Clank commit `Drop` instead of
        // `KeepVerbatim`.
        let new_in_clank = new_rel.starts_with(".clank");
        let old_in_clank = old_rel.as_ref().is_some_and(|p| p.starts_with(".clank"));
        if new_in_clank || old_in_clank {
            touched_clank = true;
        }
        // Bidirectional path list: every `.clank/`-prefixed path
        // this commit's diff touched on either side. Captures
        // destinations of adds/modifies/renames AND sources of
        // deletes/renames-out. Used by the contribution check so a
        // commit that deletes a preserved path (e.g. removing
        // another plan's file under a single-plan purge) isn't
        // silently dropped.
        if new_in_clank {
            clank_paths_touched.push(new_path.to_string());
        }
        if old_in_clank && let Some(old) = old_path {
            clank_paths_touched.push(old.to_string());
        }
        let new_is_plan = is_plan_path(&new_rel);
        let old_is_plan = old_path
            .map(|p| is_plan_path(&PathBuf::from(p)))
            .unwrap_or(false);

        if new_is_plan || old_is_plan {
            // Resolve the plan key on each side. With nested-path
            // rejection (Phase 5 of event-log-and-finished), every
            // `.clank/plans/X.md` path uniquely identifies stem X,
            // so old and new keys differ iff the rename crosses
            // stems.
            let new_key = if new_is_plan {
                PlanKey::from_path(&new_rel)
            } else {
                None
            };
            let old_key = old_path.and_then(|p| PlanKey::from_path(&PathBuf::from(p)));

            let is_deletion = status_char == 'D' && !is_rename;

            if let (true, Some(old_k), Some(new_k)) = (is_rename, &old_key, &new_key)
                && old_k != new_k
            {
                // Cross-stem rename `git mv .clank/plans/foo.md
                // .clank/plans/bar.md`. Model as delete-old +
                // intro-new.
                plan_touches.push(PlanTouch {
                    plan: old_k.clone(),
                    kind: PlanTouchKind::Revision,
                    new_path: None,
                });
                plan_touches.push(PlanTouch {
                    plan: new_k.clone(),
                    kind: PlanTouchKind::Intro,
                    new_path: Some(new_rel.clone()),
                });
            } else if is_rename && old_is_plan && !new_is_plan {
                if let Some(old_k) = old_key {
                    if is_finished_path(&new_rel)
                        && let Some(fk) = plan_key_from_finished_path(&new_rel)
                    {
                        plans_finished_added.insert(fk);
                    }
                    plan_touches.push(PlanTouch {
                        plan: old_k,
                        kind: PlanTouchKind::Revision,
                        new_path: None,
                    });
                }
            } else if is_rename && !old_is_plan && new_is_plan {
                // Rename INTO `.clank/plans/<key>.md` from somewhere
                // else (e.g. resurrecting a plan from done/). Model
                // as Intro on the new key.
                if let Some(new_k) = new_key {
                    plan_touches.push(PlanTouch {
                        plan: new_k,
                        kind: PlanTouchKind::Intro,
                        new_path: Some(new_rel.clone()),
                    });
                }
            } else {
                let plan_key = match new_key.or(old_key) {
                    Some(id) => id,
                    None => continue,
                };
                let kind = match status_char {
                    'A' => PlanTouchKind::Intro,
                    _ => PlanTouchKind::Revision,
                };
                let new_path_for_touch = if is_deletion {
                    None
                } else {
                    Some(new_rel.clone())
                };
                plan_touches.push(PlanTouch {
                    plan: plan_key,
                    kind,
                    new_path: new_path_for_touch,
                });
            }
        } else if is_finished_path(&new_rel) && (status_char == 'A' || is_rename) {
            if let Some(key) = plan_key_from_finished_path(&new_rel) {
                plans_finished_added.insert(key);
            }
        } else if !new_rel.starts_with(".clank") {
            has_non_plan_code_changes = true;
        }
    }

    // Any new file in finished/ is a finish. Upgrade existing
    // delete touches, or add new Finish touches.
    for key in &plans_finished_added {
        let upgraded = plan_touches.iter_mut().any(|t| {
            if &t.plan == key && t.new_path.is_none() {
                t.kind = PlanTouchKind::Finish;
                true
            } else {
                false
            }
        });
        if !upgraded {
            plan_touches.push(PlanTouch {
                plan: key.clone(),
                kind: PlanTouchKind::Finish,
                new_path: None,
            });
        }
    }

    clank_paths.sort();
    clank_paths.dedup();
    clank_paths_touched.sort();
    clank_paths_touched.dedup();
    CommitChanges {
        plan_touches,
        has_non_plan_code_changes,
        clank_paths,
        touched_clank,
        clank_paths_touched,
    }
}

/// Walk `<repo>/.clank/agents/` and return every well-formed
/// feedback file with its body and mtime. Public for the live
/// overlay path in `rebuild_repo` and any caller that wants the
/// raw feedback set.
///
/// `parse_feedback_path` takes paths RELATIVE TO
/// `<repo>/.clank/`, so we strip that prefix before parsing
/// (the parser sees `agents/<author>/feedback/<plan-or-_>/
/// <ref>.md`).
pub fn collect_feedback_files(repo_root: &Path) -> Result<Vec<FeedbackBlob>, GitIoError> {
    let clank_root = repo_root.join(".clank");
    let agents_root = clank_root.join("agents");
    if !agents_root.exists() {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    // Depth from `agents/`: <author>/feedback/<ref>.md = 3 segments.
    walk_files(&agents_root, 3, &mut paths).map_err(|e| GitIoError::Parse {
        context: "walk agents dir".into(),
        detail: format!("{e}"),
    })?;
    let mut out = Vec::with_capacity(paths.len());
    for abs in paths {
        let Ok(rel) = abs.strip_prefix(&clank_root) else {
            continue;
        };
        let Some(parsed) = parse_feedback_path(rel) else {
            continue;
        };
        let body = std::fs::read_to_string(&abs).map_err(|e| GitIoError::Parse {
            context: "read feedback file".into(),
            detail: format!("{}: {e}", abs.display()),
        })?;
        let created_at = file_mtime_unix_secs(&abs);
        out.push(FeedbackBlob {
            abs_path: abs,
            parsed,
            body,
            created_at,
        });
    }
    Ok(out)
}

/// File mtime as unix seconds. Returns 0 with a `tracing::warn` if the
/// metadata read or unix-epoch conversion fails — the UI treats 0 as
/// "no chronological hint" rather than erroring the whole request.
pub(crate) fn file_mtime_unix_secs(path: &Path) -> i64 {
    match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(t) => match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = ?err,
                    "feedback mtime before unix epoch; falling back to 0"
                );
                0
            }
        },
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = ?err,
                "feedback mtime read failed; falling back to 0"
            );
            0
        }
    }
}

fn walk_files(root: &Path, max_depth: usize, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    fn walk(dir: &Path, depth: usize, max: usize, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        if depth > max {
            return Ok(());
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                walk(&path, depth + 1, max, out)?;
            } else if ft.is_file() {
                out.push(path);
            }
        }
        Ok(())
    }
    walk(root, 1, max_depth, out)
}

/// True iff `rel` is exactly `.clank/finished/<name>.md` (flat, no subdirs).
fn is_finished_path(rel: &Path) -> bool {
    let mut comps = rel.components().filter_map(|c| match c {
        std::path::Component::Normal(s) => s.to_str(),
        _ => None,
    });
    if comps.next() != Some(".clank") {
        return false;
    }
    if comps.next() != Some("finished") {
        return false;
    }
    let third = match comps.next() {
        Some(s) => s,
        None => return false,
    };
    comps.next().is_none() && third.ends_with(".md")
}

/// Extract the `PlanKey` from a `.clank/finished/<stem>.md` path.
fn plan_key_from_finished_path(rel: &Path) -> Option<PlanKey> {
    let mut comps = rel.components().filter_map(|c| match c {
        std::path::Component::Normal(s) => s.to_str(),
        _ => None,
    });
    if comps.next() != Some(".clank") {
        return None;
    }
    if comps.next() != Some("finished") {
        return None;
    }
    let name = comps.next()?;
    if comps.next().is_some() {
        return None;
    }
    let stem = name.strip_suffix(".md")?;
    PlanKey::parse(stem).ok()
}

fn is_plan_path(rel: &Path) -> bool {
    // `.clank/plans/<name>.md` (no nested subdirs).
    let mut comps = rel.components().filter_map(|c| match c {
        std::path::Component::Normal(s) => s.to_str(),
        _ => None,
    });
    if comps.next() != Some(".clank") {
        return false;
    }
    if comps.next() != Some("plans") {
        return false;
    }
    let third = match comps.next() {
        Some(s) => s,
        None => return false,
    };
    comps.next().is_none() && third.ends_with(".md")
}

/// The `origin` remote's fetch URL, or `None` if unset. gix-backed
/// (config), replacing `git remote get-url origin`.
pub fn origin_url(repo: &Path) -> Option<String> {
    let r = gix::open(repo).ok()?;
    let remote = r.find_remote("origin").ok()?;
    let url = remote.url(gix::remote::Direction::Fetch)?;
    Some(url.to_bstring().to_string())
}

/// Blob content of `rel` at `rev` (e.g. `"HEAD"`, `"HEAD~"`). gix-backed
/// (resolve + [`show_blob`]), replacing `git show <rev>:<rel>`. Errors
/// if the rev or path can't be resolved.
pub fn blob_at_rev(repo: &Path, rev: &str, rel: &str) -> Result<String, GitIoError> {
    let sha = resolve_commit(repo, rev)
        .ok_or_else(|| gix_err(format!("resolve `{rev}`"), "no such revision"))?;
    show_blob(repo, &sha, Path::new(rel))
}

// ── subprocess reads (gix can't reproduce git's exact OUTPUT yet) ──
// These stay `git` subprocesses behind the boundary: each depends on
// git's precise textual output (a unified-diff patch, `--name-status`
// with git's rename semantics, `check-ignore -v`'s matching rule, or
// the `%ai` date format) that gix doesn't reproduce cheaply. Converting
// them to gix is future work, invisible to callers behind these fns.

fn subprocess_err(
    context: impl Into<String>,
    code: Option<i32>,
    e: impl std::fmt::Display,
) -> GitIoError {
    GitIoError::NonZero {
        context: context.into(),
        code,
        stderr: e.to_string(),
    }
}

/// A read of the repo by `git`; generous, since a patch read may be large.
const GIT_READ_BUDGET: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The most a whole-output git read may print. Larger is an error, never
/// a cut patch.
const GIT_READ_CAP: usize = 512 << 20;

fn git_read(
    repo: &Path,
    args: &[&str],
) -> Result<crate::proc_run::Output, crate::proc_run::RunError> {
    use crate::proc_run::{Group, Out, Spec};
    crate::proc_run::run_blocking(
        Spec::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdout(Out::Capture { cap: GIT_READ_CAP })
            .stderr(Out::Ring { bytes: 64 << 10 })
            .group(Group::New),
        GIT_READ_BUDGET,
    )
}

fn read_git_stdout(repo: &Path, args: &[&str]) -> Result<Vec<u8>, GitIoError> {
    let out = git_read(repo, args)
        .map_err(|e| subprocess_err(format!("git {}", args.join(" ")), None, e))?;
    if !out.status.success() {
        return Err(subprocess_err(
            format!("git {}", args.join(" ")),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim(),
        ));
    }
    Ok(out.stdout)
}

/// `git worktree list --porcelain`: the main worktree first, then every
/// linked one. A subprocess because callers parse git's porcelain text;
/// rebuilding it from gix's worktree proxies is the same future work as
/// the reads above.
pub fn worktree_list_porcelain(repo: &Path) -> Result<String, GitIoError> {
    let stdout = read_git_stdout(repo, &["worktree", "list", "--porcelain"])?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// `git diff-tree --no-commit-id --name-status [-M] -r HEAD` → the
/// non-empty `<status>\t<path>[\t<path2>]` lines. `detect_renames`
/// adds `-M`. Used by `purge --amend` and `unfinish`'s finish-shape
/// guards, which depend on git's exact name-status + rename semantics.
pub fn diff_tree_name_status(repo: &Path, detect_renames: bool) -> Result<Vec<String>, GitIoError> {
    let mut args = vec!["diff-tree", "--no-commit-id", "--name-status"];
    if detect_renames {
        args.push("-M");
    }
    args.extend(["-r", "HEAD"]);
    let stdout = read_git_stdout(repo, &args)?;
    Ok(String::from_utf8_lossy(&stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// The tip sha of `branch` in `repo`, if it exists.
pub fn branch_tip(repo: &Path, branch: &str) -> Option<String> {
    let out = git_read(repo, &["rev-parse", "--verify", "--quiet", branch]).ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

/// How many commits reachable from `tip` are reachable from NO ref in
/// `repo` — i.e. would be lost if `tip`'s only other home were
/// deleted.
///
/// Asked of the SOURCE repo against its CURRENT refs. Asking the clone
/// about its own `refs/remotes` instead is unsound: those are cached
/// at clone time, so a branch the source has since rewound or purged
/// still reads as "the source has it" and would authorize deleting the
/// last live copy of that history (codex on d1729f5).
///
/// `Err` when the source cannot answer — including when it does not
/// have the object at all, which is itself proof the commits are
/// unique. Callers MUST treat any error as "unique", never as "safe".
///
/// Stays `git`: gix has no revwalk-with-boundary equivalent of
/// `rev-list --not --all` yet.
pub fn commits_unreachable_from_refs(repo: &Path, tip: &str) -> Result<usize, GitIoError> {
    let out = git_read(repo, &["rev-list", "--count", tip, "--not", "--all"]).map_err(|e| {
        GitIoError::Parse {
            context: "git rev-list".into(),
            detail: e.to_string(),
        }
    })?;
    if !out.status.success() {
        return Err(GitIoError::Parse {
            context: "git rev-list".into(),
            detail: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<usize>()
        .map_err(|e| GitIoError::Parse {
            context: "git rev-list count".into(),
            detail: e.to_string(),
        })
}

/// The name and email a commit records for whoever makes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub name: String,
    pub email: String,
}

/// Who git would record committing in `dir`, which need not be inside a
/// repository, or git's own refusal when it would refuse. Why not gix:
/// gix reads only configured identity, while `git commit` also derives one
/// from the account and host where none is configured, and refuses where
/// that fails; `git var` answers exactly as `git commit` would.
pub fn committer_ident(dir: &Path) -> anyhow::Result<Ident> {
    let out = git_read(dir, &["var", "GIT_COMMITTER_IDENT"])
        .map_err(|e| anyhow::anyhow!("asking git who commits: {e}"))?;
    anyhow::ensure!(
        out.status.success(),
        "git has no identity to commit with: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    parse_ident(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
        anyhow::anyhow!(
            "git named an identity clank cannot read: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        )
    })
}

/// `Name <email> <seconds> <zone>`, as `git var` prints an identity.
fn parse_ident(line: &str) -> Option<Ident> {
    let (name, rest) = line.trim().split_once(" <")?;
    let (email, _when) = rest.split_once('>')?;
    Some(Ident {
        name: name.trim().to_string(),
        email: email.to_string(),
    })
}

/// `git check-ignore -v <rel>`: `Some(rule)` (the first `-v` line — the
/// matching gitignore source) if git ignores `rel`, else `None`. The
/// path needn't exist; git matches patterns. `None` on spawn failure.
pub fn check_ignore(repo: &Path, rel: &str) -> Option<String> {
    let path = repo.join(rel);
    let path = path.to_string_lossy();
    let out = git_read(repo, &["check-ignore", "-v", &path]).ok()?;
    if out.status.code() != Some(0) {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim_end()
            .to_string(),
    )
}

/// `git diff <range>` patch text (range is `a..b` or a single rev).
/// git's exact unified-diff format is the contract (it's written to a
/// patch file), so this stays git.
pub fn diff_range_patch(repo: &Path, range: &str) -> Result<Vec<u8>, GitIoError> {
    read_git_stdout(repo, &["diff", range])
}

/// `git show --format=fuller --patch <sha>` — a commit's patch with a
/// fuller header (for stacked-diff synthesis).
pub fn commit_show_patch(repo: &Path, sha: &str) -> Result<Vec<u8>, GitIoError> {
    read_git_stdout(repo, &["show", "--format=fuller", "--patch", sha])
}

/// What `--numstat` had to say about one path.
///
/// `Binary` and `Unknown` are NOT the same thing: the first is git
/// declining to count lines, the second is a row that could not be
/// joined. Conflating them makes an unparsed path invisible, since a
/// binary is deliberately never fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Counts {
    Lines(u64, u64),
    /// git's `-\t-`.
    Binary,
    /// No numstat row reached this path.
    Unknown,
}

/// One changed path in a commit, from `--raw` (status) and
/// `--numstat` (counts). Counts alone cannot say WHAT happened — a
/// deletion, a lines-only edit and a file emptied in place are all
/// `0  N` — so the status is read from raw and never inferred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedPath {
    /// git's status letter: `A`, `D`, `M`, `R`, `C`, `T`.
    pub status: char,
    pub path: String,
    /// A rename's or copy's source.
    pub from: Option<String>,
    pub counts: Counts,
}

impl ChangedPath {
    /// Only a declared binary. An unjoined row is fetched like any
    /// other text file rather than hidden as if it had no lines.
    pub fn is_binary(&self) -> bool {
        matches!(self.counts, Counts::Binary)
    }
    pub fn is_delete(&self) -> bool {
        self.status == 'D'
    }
}

/// Every path a commit changed, with its status and line counts and
/// nothing else — bounded by the number of files, never by their
/// content. This is what lets a caller decide which patches are worth
/// fetching before fetching any of them.
///
/// NUL-delimited both ways: a display path cannot be split on
/// whitespace, and a rename row carries two of them.
pub fn commit_changed_paths(repo: &Path, sha: &str) -> Result<Vec<ChangedPath>, GitIoError> {
    let raw = read_git_stdout(
        repo,
        &[
            "show",
            "--raw",
            "-z",
            "--no-renames",
            "--pretty=format:",
            sha,
        ],
    )?;
    let nums = read_git_stdout(
        repo,
        &[
            "show",
            "--numstat",
            "-z",
            "--no-renames",
            "--pretty=format:",
            sha,
        ],
    )?;
    let mut out = parse_raw_z(&String::from_utf8_lossy(&raw));
    let counts = parse_numstat_z(&String::from_utf8_lossy(&nums));
    for entry in &mut out {
        entry.counts = counts.get(&entry.path).copied().unwrap_or(Counts::Unknown);
    }
    Ok(out)
}

/// `:<mode> <mode> <sha> <sha> <STATUS>\0<path>\0[<path2>\0]` per
/// change. `--no-renames` keeps this to one path per row, which is
/// what the rest of the pipeline wants; the second-path handling is
/// kept so turning renames back on cannot silently mis-pair rows.
fn parse_raw_z(text: &str) -> Vec<ChangedPath> {
    let mut out = Vec::new();
    let mut fields = text.split('\0').filter(|s| !s.is_empty()).peekable();
    while let Some(meta) = fields.next() {
        let Some(rest) = meta.strip_prefix(':') else {
            continue;
        };
        let Some(status_field) = rest.split(' ').nth(4) else {
            continue;
        };
        let Some(status) = status_field.chars().next() else {
            continue;
        };
        let Some(path) = fields.next() else { break };
        // R and C carry a second path: the row is `from` then `to`.
        let (from, path) = if matches!(status, 'R' | 'C') {
            match fields.next() {
                Some(to) => (Some(path.to_string()), to.to_string()),
                None => (None, path.to_string()),
            }
        } else {
            (None, path.to_string())
        };
        out.push(ChangedPath {
            status,
            path,
            from,
            counts: Counts::Unknown,
        });
    }
    out
}

/// `<added>\t<removed>\t<path>\0` per change under `-z`, with `-` for
/// both counts when the content is binary.
///
/// Only the TWO count separators are structure; every byte after them
/// is the path, tabs included. A filename may contain a tab, and `-z`
/// does not quote it — splitting on all tabs silently shortens such a
/// path, which then joins to nothing.
fn parse_numstat_z(text: &str) -> std::collections::BTreeMap<String, Counts> {
    let mut out = std::collections::BTreeMap::new();
    let mut fields = text.split('\0').filter(|s| !s.is_empty()).peekable();
    while let Some(record) = fields.next() {
        let mut parts = record.splitn(3, '\t');
        let added = parts.next().unwrap_or("");
        let removed = parts.next().unwrap_or("");
        // A rename under `-z` ends its counts with an empty path and
        // carries `from` then `to` as their own NUL fields; the `to`
        // is the path the rest of the pipeline knows.
        let path = match parts.next().filter(|p| !p.is_empty()) {
            Some(p) => p.to_string(),
            None => {
                let Some(first) = fields.next() else { break };
                match fields.next() {
                    Some(to) => to.to_string(),
                    None => first.to_string(),
                }
            }
        };
        let counts = match (added.parse::<u64>(), removed.parse::<u64>()) {
            (Ok(a), Ok(r)) => Counts::Lines(a, r),
            // `-\t-` is git saying "binary", not "zero".
            _ => Counts::Binary,
        };
        out.insert(path, counts);
    }
    out
}

/// Run a git command and keep at most `cap` bytes of its output.
///
/// Subprocess, not gix: what is bounded here is git's own unified-diff
/// text, which gix cannot yet reproduce byte for byte — and a streamed
/// pipe is the only way to stop reading it early.
///
/// The point is that the REST IS NEVER HELD: `git show` of a commit
/// that deleted a hundred megabytes would otherwise be buffered whole
/// before anyone could decline to use it. Output landing exactly on the
/// cap is not reported as cut; past it, the child is killed and reaped.
pub fn bounded_git_stdout(
    repo: &Path,
    args: &[&str],
    cap: usize,
) -> Result<BoundedOutput, GitIoError> {
    use crate::proc_run::{Out, RunError, Spec, Stdin};
    let ran = crate::proc_run::run_blocking(
        Spec::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(Stdin::Inherit)
            .stdout(Out::Capture { cap }),
        GIT_READ_BUDGET,
    );
    match ran {
        Ok(out) => Ok(BoundedOutput {
            bytes: out.stdout,
            truncated: false,
        }),
        Err(RunError::Overflow { kept, .. }) => Ok(BoundedOutput {
            bytes: kept,
            truncated: true,
        }),
        Err(e) => Err(subprocess_err(format!("git {}", args.join(" ")), None, e)),
    }
}

/// One file's patch, at most `cap` bytes of it.
///
/// Fetched per path so a commit's other files cannot make this one
/// expensive, and never fetched at all for a deletion or a binary —
/// their bodies are the thing that filled 166 GB.
///
/// `--literal-pathspecs` is load-bearing, not tidiness: `--` takes a
/// PATHSPEC, so a file actually named `a*.txt` would otherwise fetch
/// every `a….txt` in the commit. A caller that then took the first
/// patch would show a DIFFERENT file — including the body of a
/// deleted one this whole path exists to never read.
pub fn file_patch_text(
    repo: &Path,
    sha: &str,
    path: &str,
    cap: usize,
) -> Result<BoundedOutput, GitIoError> {
    bounded_git_stdout(
        repo,
        &[
            "--literal-pathspecs",
            "show",
            "--no-color",
            "--pretty=format:",
            "--no-renames",
            sha,
            "--",
            path,
        ],
        cap,
    )
}

/// What a bounded read returned, and whether there was more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedOutput {
    pub bytes: Vec<u8>,
    /// True when the producer had more to say than `cap` allowed.
    pub truncated: bool,
}

/// `(author "Name <email>", date "%ai", body)` for `sha`, all empty on
/// failure. Kept on git for the `%ai` date format `clank log` displays.
pub fn commit_meta(repo: &Path, sha: &CommitSha) -> (String, String, String) {
    let Ok(stdout) = read_git_stdout(
        repo,
        &["log", "-1", "--format=%an <%ae>%n%ai%n%B", sha.as_str()],
    ) else {
        return (String::new(), String::new(), String::new());
    };
    let text = String::from_utf8_lossy(&stdout);
    let mut lines = text.lines();
    let author = lines.next().unwrap_or("").to_string();
    let date = lines.next().unwrap_or("").to_string();
    let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    (author, date, body)
}

#[cfg(test)]
mod tests {

    #[test]
    fn an_identity_is_read_as_git_var_prints_it() {
        assert_eq!(
            super::parse_ident("Ada Lovelace <ada@example.com> 1797367344 +1100\n"),
            Some(super::Ident {
                name: "Ada Lovelace".into(),
                email: "ada@example.com".into(),
            })
        );
        assert_eq!(
            super::parse_ident("Ada <> 1797367344 +1100"),
            Some(super::Ident {
                name: "Ada".into(),
                email: String::new(),
            })
        );
        assert_eq!(super::parse_ident("no identity"), None);
    }

    /// Counts cannot say what happened; status must come from `--raw`.
    /// Measured: a lines-only edit, a deletion and a file emptied in
    /// place are all `0  N` in numstat.
    #[test]
    fn changed_paths_carry_status_that_counts_cannot_give() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("keep.txt"), "a\nb\nc\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "x\ny\n").unwrap();
        std::fs::write(repo.join("empty.txt"), "p\nq\n").unwrap();
        std::fs::write(repo.join("with space.txt"), "s\n").unwrap();
        std::fs::write(repo.join("tab\tname.txt"), "u\n").unwrap();
        std::fs::write(repo.join("pic.bin"), [0u8, 1, 2, 0, 3]).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);

        std::fs::write(repo.join("keep.txt"), "a\n").unwrap(); // lines removed
        std::fs::remove_file(repo.join("gone.txt")).unwrap(); // deleted
        std::fs::write(repo.join("empty.txt"), "").unwrap(); // emptied
        std::fs::write(repo.join("with space.txt"), "s\nt\n").unwrap();
        std::fs::write(repo.join("tab\tname.txt"), "u\nv\n").unwrap();
        std::fs::write(repo.join("pic.bin"), [0u8, 9, 9, 0, 9]).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "change"]);

        let head = String::from_utf8(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();
        let changed = commit_changed_paths(repo, &head).unwrap();
        let by = |p: &str| {
            changed
                .iter()
                .find(|c| c.path == p)
                .unwrap_or_else(|| panic!("{p} missing from {changed:?}"))
        };
        assert_eq!(by("gone.txt").status, 'D', "{changed:?}");
        assert_eq!(by("empty.txt").status, 'M', "emptied is not deleted");
        assert_eq!(by("keep.txt").status, 'M', "lines removed is not deleted");
        // All three are the same counts — which is the whole point.
        assert_eq!(by("gone.txt").counts, Counts::Lines(0, 2));
        assert_eq!(by("empty.txt").counts, Counts::Lines(0, 2));
        assert_eq!(by("keep.txt").counts, Counts::Lines(0, 2));
        // A path with a space survives, because `-z` says where it ends;
        // a path with a TAB survives only if the counts are split on
        // the two separators and not on every tab.
        assert_eq!(
            by("tab\tname.txt").counts,
            Counts::Lines(1, 0),
            "{changed:?}"
        );
        assert!(!by("tab\tname.txt").is_binary(), "not binary either");
        // A path with a space survives, because `-z` says where it ends.
        assert_eq!(by("with space.txt").counts, Counts::Lines(1, 0));
        // Binary is `None`, not zero.
        assert!(by("pic.bin").is_binary(), "{changed:?}");
        assert!(!by("keep.txt").is_binary(), "text is not binary");
        // The predicates callers branch on read the STATUS. Derive
        // them from the counts instead and all three become deletions.
        assert!(by("gone.txt").is_delete());
        assert!(!by("empty.txt").is_delete(), "emptied is not deleted");
        assert!(!by("keep.txt").is_delete(), "lines removed is not deleted");
    }

    /// `--` takes a pathspec. A file named `a*.txt` fetched without
    /// literal semantics brings back every `a?.txt` in the commit —
    /// including a deleted one, whose body is the thing this pipeline
    /// exists to never read.
    #[test]
    fn a_glob_shaped_name_fetches_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("a*.txt"), "STAR_WAS_HERE\n").unwrap();
        std::fs::write(repo.join("a!.txt"), "BANG_MUST_NOT_APPEAR\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        std::fs::write(repo.join("a*.txt"), "STAR_IS_CHANGED\n").unwrap();
        std::fs::remove_file(repo.join("a!.txt")).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "star and bang"]);

        let patch = file_patch_text(repo, "HEAD", "a*.txt", 1 << 16).unwrap();
        let text = String::from_utf8_lossy(&patch.bytes).to_string();
        assert!(text.contains("STAR_IS_CHANGED"), "its own patch: {text}");
        assert!(
            !text.contains("BANG_MUST_NOT_APPEAR"),
            "and nobody else's: {text}"
        );
        assert_eq!(
            text.matches("diff --git").count(),
            1,
            "exactly one file: {text}"
        );
    }

    /// A filename may contain a tab, and `-z` does not quote it. Only
    /// the two count separators are structure.
    #[test]
    fn a_tab_inside_a_name_still_joins_to_its_counts() {
        let counts = parse_numstat_z("1\t0\ttab\tname.txt\0-\t-\tpic.bin\0");
        assert_eq!(
            counts.get("tab\tname.txt").copied(),
            Some(Counts::Lines(1, 0)),
            "{counts:?}"
        );
        assert_eq!(counts.get("pic.bin").copied(), Some(Counts::Binary));
        // A path that joined to nothing is UNKNOWN, never binary:
        // a binary is deliberately never fetched, so calling it one
        // would hide the file entirely.
        assert_eq!(counts.get("absent.txt").copied(), None);
        let unjoined = ChangedPath {
            status: 'M',
            path: "absent.txt".to_string(),
            from: None,
            counts: Counts::Unknown,
        };
        assert!(
            !unjoined.is_binary(),
            "unknown counts must not hide a file as binary"
        );
    }

    /// A rename row carries TWO paths, so a parser that assumed one
    /// would pair every later row with the wrong path. `--no-renames`
    /// means production never sees one — this keeps that from being
    /// the only reason the parser is correct.
    #[test]
    fn a_rename_row_consumes_both_of_its_paths() {
        let raw = concat!(
            ":100644 100644 aaa bbb R100\0old name.txt\0new name.txt\0",
            ":100644 100644 ccc ddd M\0after.txt\0",
        );
        let rows = parse_raw_z(raw);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].status, 'R');
        assert_eq!(rows[0].from.as_deref(), Some("old name.txt"));
        assert_eq!(rows[0].path, "new name.txt");
        // The row after a rename is where mis-pairing would show.
        assert_eq!(rows[1].path, "after.txt", "{rows:?}");
        assert_eq!(rows[1].status, 'M');
        assert!(rows[1].from.is_none());
    }

    /// A bounded read keeps the cap and nothing more, tells the truth
    /// about having been cut, and does not report a cut when the
    /// output happened to land exactly on the cap.
    #[test]
    fn a_bounded_read_keeps_the_cap_and_says_when_there_was_more() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .unwrap();
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "t"]);
        let big: String = (0..20_000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(repo.join("big.txt"), &big).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "big"]);

        let out = bounded_git_stdout(repo, &["show", "--pretty=format:", "HEAD"], 4096).unwrap();
        assert_eq!(out.bytes.len(), 4096, "kept exactly the cap");
        assert!(out.truncated, "and said there was more");

        // A cap far past the output: nothing is cut, and the flag says so.
        let all = bounded_git_stdout(
            repo,
            &["show", "--pretty=format:", "--numstat", "HEAD"],
            1 << 20,
        )
        .unwrap();
        assert!(!all.truncated, "a cap nobody reached is not a truncation");

        // And exactly ON the cap: `cap + 1` is how that is told apart.
        let exact = bounded_git_stdout(
            repo,
            &["show", "--pretty=format:", "--numstat", "HEAD"],
            all.bytes.len(),
        )
        .unwrap();
        assert!(
            !exact.truncated,
            "output landing on the cap is not truncated: {} bytes",
            exact.bytes.len()
        );
    }
    #[test]
    fn error_display_carries_provenance() {
        // The bug this pins (tui-transient-refresh-resilience): a
        // gix status-walk failure rendered as "git git status item:
        // exit None: …" — a subprocess death that never happened.
        // Provenance is set at construction; display never infers.
        let g = gix_err("status item", "IO error while reading");
        assert_eq!(g.to_string(), "gix status item: IO error while reading");
        // The REAL open path (codex 889c637): context strings must
        // not smuggle a backend name back in — "gix gix open" and
        // "gix git status" are the regression.
        let real = match super::open(Path::new("/nonexistent-clank-test-repo")) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("open must fail"),
        };
        assert!(real.starts_with("gix open `"), "{real}");
        // No doubled backend prefix and no subprocess costume — the
        // upstream prose may legitimately say "git repository".
        assert!(
            !real.contains("gix gix") && !real.contains("exit"),
            "{real}"
        );
        let spawn = subprocess_err("log --oneline", None, "spawn failed");
        assert_eq!(
            spawn.to_string(),
            "git log --oneline: exit None: spawn failed"
        );
        let exit = subprocess_err("log", Some(128), "fatal: bad revision");
        assert_eq!(
            exit.to_string(),
            "git log: exit Some(128): fatal: bad revision"
        );
    }

    use super::*;

    fn oid(byte: u8) -> gix::ObjectId {
        gix::ObjectId::from_bytes_or_panic(&[byte; 20])
    }

    #[test]
    fn diff_gate_matrix() {
        use DiffGate::*;
        // (roots_equal, parent_clank, child_clank) → gate
        let cases = [
            // empty commit: no work at all
            (true, None, None, NoChanges),
            (true, Some(oid(1)), Some(oid(1)), NoChanges),
            // pre-clank history: absent == absent → code only
            (false, None, None, CodeOnly),
            // post-clank, commit doesn't touch .clank
            (false, Some(oid(1)), Some(oid(1)), CodeOnly),
            // .clank introduced / removed / modified → real diff
            (false, None, Some(oid(1)), FullDiff),
            (false, Some(oid(1)), None, FullDiff),
            (false, Some(oid(1)), Some(oid(2)), FullDiff),
        ];
        for (roots_equal, parent, child, want) in cases {
            assert_eq!(
                diff_gate(roots_equal, parent, child),
                want,
                "roots_equal={roots_equal} parent={parent:?} child={child:?}"
            );
        }
    }

    #[test]
    fn a_head_with_two_parents_is_a_merge() {
        use std::process::Command;
        fn git(dir: &Path, args: &[&str]) {
            let ok = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        git(d, &["init", "--quiet", "--initial-branch=main"]);
        git(d, &["config", "user.email", "t@t"]);
        git(d, &["config", "user.name", "t"]);
        std::fs::write(d.join("f.txt"), "x").unwrap();
        git(d, &["add", "-A"]);
        git(d, &["commit", "--quiet", "-m", "base"]);
        git(d, &["checkout", "--quiet", "-b", "side"]);
        std::fs::write(d.join("g.txt"), "y").unwrap();
        git(d, &["add", "-A"]);
        git(d, &["commit", "--quiet", "-m", "side work"]);
        git(d, &["checkout", "--quiet", "main"]);
        let head_facts = || {
            let mut state = crate::repo_state::RepoState::empty(d.to_path_buf());
            state.head = rev_parse_head(d).unwrap();
            open(d).unwrap().head_commit(&state).expect("a HEAD")
        };
        assert!(!head_facts().merge, "an ordinary commit");
        git(
            d,
            &["merge", "--quiet", "--no-ff", "-m", "Merge side", "side"],
        );
        assert!(head_facts().merge, "a two-parent commit");
    }

    #[test]
    fn git_dir_is_per_worktree_common_dir_is_shared() {
        use std::process::Command;
        fn git(dir: &Path, args: &[&str]) {
            let ok = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        }
        let main = tempfile::tempdir().unwrap();
        let m = main.path();
        git(m, &["init", "--quiet", "--initial-branch=main"]);
        git(m, &["config", "user.email", "t@t"]);
        git(m, &["config", "user.name", "t"]);
        std::fs::write(m.join("f.txt"), "x").unwrap();
        git(m, &["add", "-A"]);
        git(m, &["commit", "--quiet", "-m", "base"]);

        let wt_root = tempfile::tempdir().unwrap();
        let wt = wt_root.path().join("wt");
        git(
            m,
            &[
                "worktree",
                "add",
                "--quiet",
                wt.to_str().unwrap(),
                "-b",
                "feat",
            ],
        );
        assert!(
            wt.join(".git").is_file(),
            "linked worktree `.git` is a file"
        );

        // common_dir is SHARED — identical from the main checkout and
        // the linked worktree.
        let common_m = common_dir(m).unwrap().canonicalize().unwrap();
        let common_wt = common_dir(&wt).unwrap().canonicalize().unwrap();
        assert_eq!(common_m, common_wt, "common dir is shared");

        // git_dir is PER-WORKTREE — differs, and the worktree's lives
        // under the common dir's `worktrees/`. (This is why hooks must
        // use common_dir but `clank-rewrite` uses git_dir.)
        let gd_m = git_dir(m).unwrap().canonicalize().unwrap();
        let gd_wt = git_dir(&wt).unwrap().canonicalize().unwrap();
        assert_ne!(gd_m, gd_wt, "per-worktree gitdir differs");
        assert!(
            gd_wt.starts_with(common_wt.join("worktrees")),
            "worktree gitdir under common/worktrees; got {gd_wt:?}"
        );
        assert!(git_dir(&wt).unwrap().is_absolute());
    }

    #[test]
    fn untracked_matches_git_for_fileless_dirs_and_symlinks() {
        use std::process::Command;
        fn git(dir: &Path, args: &[&str]) {
            let ok = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        }
        // git's own porcelain untracked set, normalized (strip `?? ` and
        // any trailing `/` so it compares to gix's collapsed paths).
        fn git_untracked(dir: &Path) -> Vec<String> {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["status", "--porcelain"])
                .output()
                .unwrap();
            let mut v: Vec<String> = String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .filter_map(|l| l.strip_prefix("?? "))
                .map(|p| p.trim_end_matches('/').to_string())
                .collect();
            v.sort();
            v
        }
        fn norm(mut v: Vec<String>) -> Vec<String> {
            for p in &mut v {
                *p = p.trim_end_matches('/').to_string();
            }
            v.sort();
            v
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "--quiet", "--initial-branch=main"]);
        git(root, &["config", "user.email", "t@t"]);
        git(root, &["config", "user.name", "t"]);
        std::fs::write(root.join("tracked.txt"), "v1").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "--quiet", "-m", "base"]);

        // The bug: a directory whose whole subtree is empty directories.
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        // A directory whose ONLY descendant is a symlink (no regular file)
        // — git counts the symlink as content, so this MUST stay untracked.
        std::fs::create_dir_all(root.join("e")).unwrap();
        std::os::unix::fs::symlink("tracked.txt", root.join("e/link")).unwrap();
        // Positive control: a directory containing a regular file.
        std::fs::create_dir_all(root.join("c")).unwrap();
        std::fs::write(root.join("c/d.txt"), "x").unwrap();
        // A modified tracked file lands in `changed`, not `untracked`.
        std::fs::write(root.join("tracked.txt"), "v2").unwrap();

        let st = working_tree_status(root).unwrap();
        let untracked = norm(st.untracked.clone());

        // Agrees with git exactly: `c` and `e` collapsed, `a` absent.
        assert_eq!(untracked, git_untracked(root));
        assert_eq!(untracked, vec!["c".to_string(), "e".to_string()]);
        assert!(
            !st.untracked.iter().any(|p| p.trim_end_matches('/') == "a"),
            "fileless dir `a/b` must not be untracked: {:?}",
            st.untracked
        );
        assert!(
            st.changed.iter().any(|p| p == "tracked.txt"),
            "modified tracked file still detected: {:?}",
            st.changed
        );
    }

    /// Metadata past a filesystem boundary belongs to a repository no
    /// git command would discover from below it.
    #[test]
    fn metadata_past_the_filesystem_limit_is_not_looked_for() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        let mount = root.path().join("mnt");
        let start = mount.join("work");
        std::fs::create_dir_all(&start).unwrap();
        assert_eq!(
            git_metadata_on_path(&start, None, |p| Ok(p.exists())),
            Ok(Some(root.path().join(".git")))
        );
        assert_eq!(
            git_metadata_on_path(&start, Some(root.path()), |p| Ok(p.exists())),
            Ok(None)
        );
    }

    #[test]
    fn an_unreadable_path_entry_is_unknown_not_absent() {
        let dir = tempfile::tempdir().unwrap();
        let denied = |path: &Path| {
            if path.ends_with(".git") {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                Ok(false)
            }
        };
        assert!(git_metadata_on_path(dir.path(), None, denied).is_err());
        assert_eq!(
            git_metadata_on_path(dir.path(), None, |_| Ok(false)),
            Ok(None)
        );
    }

    #[test]
    fn discover_work_dir_searches_upward_and_none_outside() {
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["init", "--quiet"])
                .status()
                .unwrap()
                .success()
        );
        // Upward search: from a nested subdir → the repo's work root
        // (matches `git rev-parse --show-toplevel`).
        let sub = root.join("a/b");
        std::fs::create_dir_all(&sub).unwrap();
        let found = discover_work_dir(&sub).unwrap().unwrap();
        assert_eq!(
            found.canonicalize().unwrap(),
            root.canonicalize().unwrap(),
            "discover from a subdir returns the toplevel"
        );
        // Outside any repo → None (caller bails / falls back).
        let outside = tempfile::tempdir().unwrap();
        assert!(discover_work_dir(outside.path()).unwrap().is_none());
    }

    #[test]
    fn config_bool_honors_git_bool_syntax() {
        use std::process::Command;
        fn git(dir: &Path, args: &[&str]) {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        git(r, &["init", "--quiet"]);
        let key = "branch.foo.protect";
        // Absent → None.
        assert_eq!(config_bool(r, key).unwrap(), None);
        // git's truthy/falsy spellings (the reason to use gix's parser
        // over a hand-rolled match).
        for truthy in ["true", "1", "yes", "on"] {
            git(r, &["config", key, truthy]);
            assert_eq!(config_bool(r, key).unwrap(), Some(true), "{truthy}");
        }
        for falsy in ["false", "0", "no", "off"] {
            git(r, &["config", key, falsy]);
            assert_eq!(config_bool(r, key).unwrap(), Some(false), "{falsy}");
        }
    }

    #[test]
    fn commit_subject_and_body_match_git() {
        use std::process::Command;
        fn git(dir: &Path, args: &[&str]) {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        git(r, &["init", "--quiet"]);
        git(r, &["config", "user.email", "t@t"]);
        git(r, &["config", "user.name", "t"]);
        std::fs::write(r.join("f"), "x").unwrap();
        git(r, &["add", "-A"]);
        // `-m subject -m body` → subject + body separated by a blank.
        git(
            r,
            &[
                "commit",
                "--quiet",
                "-m",
                "the subject",
                "-m",
                "line 1\nline 2",
            ],
        );

        let head = rev_parse_head(r).unwrap().unwrap();
        assert_eq!(commit_subject_at(r, &head).unwrap(), "the subject");
        assert_eq!(commit_body_at(r, &head).unwrap().trim(), "line 1\nline 2");
    }

    #[test]
    fn current_branch_reads_head_and_none_when_detached() {
        use std::process::Command;
        fn git(dir: &Path, args: &[&str]) {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        git(r, &["init", "--quiet", "--initial-branch=main"]);
        git(r, &["config", "user.email", "t@t"]);
        git(r, &["config", "user.name", "t"]);
        std::fs::write(r.join("f"), "x").unwrap();
        git(r, &["add", "-A"]);
        git(r, &["commit", "--quiet", "-m", "c"]);

        assert_eq!(current_branch_at(r).unwrap().as_deref(), Some("main"));

        // Detached HEAD → None (the old `symbolic-ref` exited non-zero).
        let head = rev_parse_head(r).unwrap().unwrap();
        git(r, &["checkout", "--quiet", head.as_str()]);
        assert_eq!(current_branch_at(r).unwrap(), None);
    }

    #[test]
    fn log_decoration_reads_are_local_and_skip_absent_refs() {
        use std::process::Command;
        fn git(dir: &Path, args: &[&str]) {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        git(r, &["init", "--quiet", "--initial-branch=master"]);
        git(r, &["config", "user.email", "t@t"]);
        git(r, &["config", "user.name", "t"]);
        std::fs::write(r.join("f"), "x").unwrap();
        git(r, &["add", "-A"]);
        git(r, &["commit", "--quiet", "-m", "c1"]);
        // A remote-tracking ref with NO network: write the ref directly.
        git(r, &["update-ref", "refs/remotes/origin/master", "HEAD"]);
        git(r, &["config", "branch.master.remote", "origin"]);
        git(r, &["config", "branch.master.merge", "refs/heads/master"]);

        let g = open(r).unwrap();

        // Upstream comes from local config alone; unset tracking → None.
        assert_eq!(
            g.upstream_short_name("master").as_deref(),
            Some("origin/master")
        );
        assert_eq!(g.upstream_short_name("untracked"), None);

        // Both names resolve to the same tip; unknown names are skipped
        // silently and order is preserved.
        let head = rev_parse_head(r).unwrap().unwrap();
        let tips = g.ref_tips(&["master".into(), "origin/master".into(), "ghost".into()]);
        assert_eq!(
            tips.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["master", "origin/master"]
        );
        assert!(tips.iter().all(|(_, sha)| sha == &head));

        // The main checkout answers its own branch; a linked worktree
        // answers the MAIN worktree's branch, not its own.
        assert_eq!(g.main_worktree_branch().as_deref(), Some("master"));
        let wt = r.join("wt");
        git(
            r,
            &[
                "worktree",
                "add",
                "--quiet",
                wt.to_str().unwrap(),
                "-b",
                "feature",
            ],
        );
        assert_eq!(current_branch_at(&wt).unwrap().as_deref(), Some("feature"));
        assert_eq!(
            open(&wt).unwrap().main_worktree_branch().as_deref(),
            Some("master")
        );
    }

    #[test]
    fn resolve_commit_resolves_revs_and_none_for_unknown() {
        use std::process::Command;
        fn git(dir: &Path, args: &[&str]) {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        git(r, &["init", "--quiet", "--initial-branch=main"]);
        git(r, &["config", "user.email", "t@t"]);
        git(r, &["config", "user.name", "t"]);
        std::fs::write(r.join("f"), "x").unwrap();
        git(r, &["add", "-A"]);
        git(r, &["commit", "--quiet", "-m", "c"]);

        let head = rev_parse_head(r).unwrap().unwrap();
        // HEAD, a branch ref, and a full sha all resolve to the commit.
        assert_eq!(resolve_commit(r, "HEAD").as_ref(), Some(&head));
        assert_eq!(resolve_commit(r, "refs/heads/main").as_ref(), Some(&head));
        assert_eq!(resolve_commit(r, head.as_str()).as_ref(), Some(&head));
        // Unresolvable revs → None (matches `--verify --quiet` exit 1).
        assert_eq!(resolve_commit(r, "refs/heads/nope"), None);
        assert_eq!(resolve_commit(r, "not-a-real-rev"), None);
    }

    mod walker_equivalence {
        //! The walker must produce byte-identical `CommitEvent`s to
        //! the legacy per-commit producer (`first_parent_commits_to`
        //! plus `diff_tree_changes`) — the legacy pair is kept as
        //! the reference implementation for exactly this test.
        use super::super::*;
        use std::path::Path;
        use std::process::Command;

        fn git(repo: &Path, args: &[&str]) {
            let out = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
                .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
                .output()
                .expect("git spawns");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn write(repo: &Path, rel: &str, body: &str) {
            let abs = repo.join(rel);
            std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
            std::fs::write(abs, body).unwrap();
        }

        fn commit(repo: &Path, msg: &str) {
            git(repo, &["add", "-A"]);
            git(repo, &["commit", "--quiet", "-m", msg]);
        }

        /// Synthetic history exercising every gate path and the
        /// boundary-crossing rename semantics the full-repo diff
        /// preserves: pre-clank code commits, clank intro, plan
        /// add/modify, mixed commit, rename within .clank
        /// (plans → finished), rename OUT of .clank, rename INTO
        /// .clank, empty commit, merge (first-parent).
        fn build_fixture() -> tempfile::TempDir {
            let dir = tempfile::tempdir().unwrap();
            let r = dir.path();
            git(r, &["init", "--quiet", "-b", "main"]);
            git(r, &["config", "user.email", "t@t"]);
            git(r, &["config", "user.name", "t"]);

            // pre-clank era (root + one more code commit)
            write(r, "src/lib.rs", "// v1\n");
            commit(r, "code: root");
            write(r, "src/lib.rs", "// v2\n");
            commit(r, "code: change");
            // clank intro
            write(r, ".clank/config.json", "{}\n");
            commit(r, "clank: init");
            // plan intro
            write(r, ".clank/plans/alpha.md", "# alpha\n");
            commit(r, "[alpha] intro");
            // mixed plan + code commit
            write(r, ".clank/plans/alpha.md", "# alpha v2\n");
            write(r, "src/lib.rs", "// v3\n");
            commit(r, "[alpha] step 1");
            // code-only commit in the clank era
            write(r, "src/other.rs", "// other\n");
            commit(r, "code: unrelated");
            // empty commit
            git(r, &["commit", "--quiet", "--allow-empty", "-m", "empty"]);
            // rename within .clank: finalize (plans → finished)
            std::fs::create_dir_all(r.join(".clank/finished")).unwrap();
            git(
                r,
                &["mv", ".clank/plans/alpha.md", ".clank/finished/alpha.md"],
            );
            commit(r, "[alpha] finish");
            // rename OUT of .clank
            write(r, ".clank/plans/beta.md", "# beta\nsome body text here\n");
            commit(r, "[beta] intro");
            std::fs::create_dir_all(r.join("docs")).unwrap();
            git(r, &["mv", ".clank/plans/beta.md", "docs/beta.md"]);
            commit(r, "[beta] moved out");
            // rename INTO .clank
            git(r, &["mv", "docs/beta.md", ".clank/plans/beta.md"]);
            commit(r, "[beta] resurrected");
            // merge commit (first-parent semantics)
            git(r, &["checkout", "--quiet", "-b", "side", "HEAD~2"]);
            write(r, "src/side.rs", "// side\n");
            commit(r, "code: side branch");
            git(r, &["checkout", "--quiet", "main"]);
            git(
                r,
                &["merge", "--quiet", "--no-ff", "-m", "merge side", "side"],
            );
            dir
        }

        fn legacy_events(repo: &Path, tip: &CommitSha) -> Vec<CommitEvent> {
            let git = open(repo).unwrap();
            git.first_parent_commits_to(tip)
                .unwrap()
                .into_iter()
                .map(|meta| CommitEvent {
                    changes: git.diff_tree_changes(&meta.sha).unwrap(),
                    commit: meta.sha,
                    author_ts: meta.author_ts,
                    subject: meta.subject,
                })
                .collect()
        }

        fn head(repo: &Path) -> CommitSha {
            rev_parse_head(repo).unwrap().unwrap()
        }

        #[test]
        fn walker_matches_legacy_producer_from_root() {
            let dir = build_fixture();
            let tip = head(dir.path());
            let walked = commit_events_between_at(dir.path(), None, &tip).unwrap();
            let legacy = legacy_events(dir.path(), &tip);
            assert_eq!(walked.len(), legacy.len(), "same commit count");
            for (w, l) in walked.iter().zip(&legacy) {
                assert_eq!(w, l, "diverged at {} ({})", l.commit.as_str(), l.subject);
            }
        }

        #[test]
        fn walker_matches_legacy_producer_from_mid_range_base() {
            // Base mid-history: the walk's oldest commit must diff
            // against its REAL first parent (behind the hidden
            // base), not the empty tree.
            let dir = build_fixture();
            let tip = head(dir.path());
            let all = legacy_events(dir.path(), &tip);
            for start in [1, all.len() / 2, all.len() - 1] {
                let base = all[start - 1].commit.clone();
                let walked = commit_events_between_at(dir.path(), Some(&base), &tip).unwrap();
                assert_eq!(
                    walked,
                    all[start..],
                    "range fold from base at index {start}"
                );
            }
        }

        #[test]
        fn walker_base_equals_tip_is_empty() {
            let dir = build_fixture();
            let tip = head(dir.path());
            assert_eq!(
                commit_events_between_at(dir.path(), Some(&tip), &tip).unwrap(),
                Vec::new()
            );
        }
    }

    #[test]
    fn is_plan_path_active() {
        assert!(is_plan_path(&PathBuf::from(".clank/plans/foo.md")));
    }

    #[test]
    fn is_plan_path_rejects_done_subdir() {
        assert!(!is_plan_path(&PathBuf::from(".clank/plans/done/foo.md")));
    }

    #[test]
    fn is_not_plan_path_feedback() {
        assert!(!is_plan_path(&PathBuf::from(
            ".clank/feedback/foo/plan/alice.md"
        )));
    }

    #[test]
    fn is_not_plan_path_source() {
        assert!(!is_plan_path(&PathBuf::from("src/lib.rs")));
    }

    #[test]
    fn is_not_plan_path_too_deep() {
        assert!(!is_plan_path(&PathBuf::from(".clank/plans/sub/foo.md")));
    }

    // The 10 `parse_diff_tree_*` scenario tests that used to live
    // here have been converted to integration tests building real
    // git repos; see `crates/cli/tests/diff_tree_changes_scenarios.rs`.
    // Same scenario names, same assertions — only the input shape
    // changes (real commits + diff_tree_changes call instead of
    // synthetic stdout + parse_diff_tree call).
}
