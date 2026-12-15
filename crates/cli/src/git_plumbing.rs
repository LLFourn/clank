//! gix-backed git PLUMBING — object/tree/ref writes, the mutation
//! counterpart to [`crate::git_io`]'s reads (which stay read-only for
//! the filesystem-truth model). The history-rewrite engine (`purge` /
//! `finish --purge`) and `stash` build trees, write commit objects,
//! and move refs through this typed API instead of scattering `gix::`
//! calls. A read appears here only when it's an inseparable input to a
//! write (e.g. an original commit's author for a replay).

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;

use crate::proc_run::{self, Group, Out, Spec, Stdin};

/// Anything that can run the user's git hooks (commit, rebase, checkout,
/// cherry-pick, worktree add): hooks may run a test suite.
const GIT_HOOKED_BUDGET: Duration = Duration::from_secs(60 * 60);

/// A network fetch, over whatever transport and credential prompt the
/// user's git is configured with.
const GIT_FETCH_BUDGET: Duration = Duration::from_secs(10 * 60);

/// What a captured git mutation may print: refs, trees, porcelain
/// listings and messages, never content.
const GIT_OUTPUT_CAP: usize = 64 << 20;

fn git(repo: &Path) -> Spec {
    Spec::new("git").arg("-C").arg(repo)
}

fn output(spec: Spec, budget: Duration) -> anyhow::Result<proc_run::Output> {
    let _permit = crate::upgrade::writing()?;
    let what = spec.display();
    proc_run::run_blocking(
        spec.stdout(Out::Capture {
            cap: GIT_OUTPUT_CAP,
        })
        .stderr(Out::Ring { bytes: 64 << 10 })
        .group(Group::New),
        budget,
    )
    .with_context(|| format!("running `{what}`"))
}

fn open(repo: &Path) -> anyhow::Result<gix::Repository> {
    let _permit = crate::upgrade::writing()?;
    gix::open(repo).with_context(|| format!("gix open `{}`", repo.display()))
}

fn parse_oid(sha: &str) -> anyhow::Result<gix::ObjectId> {
    gix::ObjectId::from_hex(sha.as_bytes()).with_context(|| format!("parse sha `{sha}`"))
}

/// The SHA of `<sha>`'s tree — replaces `git rev-parse <sha>^{tree}`.
pub fn commit_tree_oid(repo: &Path, sha: &str) -> anyhow::Result<String> {
    let r = open(repo)?;
    Ok(r.find_commit(parse_oid(sha)?)
        .with_context(|| format!("find commit `{sha}`"))?
        .tree_id()
        .with_context(|| format!("tree of `{sha}`"))?
        .detach()
        .to_string())
}

/// Build a new tree from `<commit_sha>`'s tree with each of
/// `strip_paths` removed — edited IN MEMORY (no scratch index, no
/// `GIT_INDEX_FILE`, so nothing can ENOTDIR on a linked worktree's
/// `.git` file). A path absent from the tree is a no-op.
pub fn strip_tree(repo: &Path, commit_sha: &str, strip_paths: &[String]) -> anyhow::Result<String> {
    let r = open(repo)?;
    let tree_id = r
        .find_commit(parse_oid(commit_sha)?)
        .with_context(|| format!("find commit `{commit_sha}`"))?
        .tree_id()
        .with_context(|| format!("tree of `{commit_sha}`"))?;
    let mut editor = r
        .edit_tree(tree_id)
        .with_context(|| format!("edit tree of `{commit_sha}`"))?;
    for path in strip_paths {
        editor
            .remove(path.as_str())
            .with_context(|| format!("strip `{path}`"))?;
    }
    Ok(editor
        .write()
        .context("write stripped tree")?
        .detach()
        .to_string())
}

/// What re-applying a commit's change onto another tree produced.
pub enum Replayed {
    Tree(String),
    /// The paths the change could not be applied to cleanly.
    Conflicts(Vec<String>),
}

/// Re-apply `sha`'s CHANGE — its first parent to it — onto `onto_tree`,
/// as cherry-pick would, entirely in the object database: the worktree,
/// index and sequencer state are never touched, so a conflict leaves
/// nothing to abort. A root commit's change is taken against the empty
/// tree.
pub fn replay_change(repo: &Path, sha: &str, onto_tree: &str) -> anyhow::Result<Replayed> {
    let r = open(repo)?;
    let commit = r
        .find_commit(parse_oid(sha)?)
        .with_context(|| format!("find commit `{sha}`"))?;
    let theirs = commit
        .tree_id()
        .with_context(|| format!("tree of `{sha}`"))?
        .detach();
    let base = match commit.parent_ids().next() {
        Some(parent) => r
            .find_commit(parent)
            .with_context(|| format!("find parent of `{sha}`"))?
            .tree_id()
            .with_context(|| format!("tree of the parent of `{sha}`"))?
            .detach(),
        None => r.empty_tree().id,
    };
    let options = r.tree_merge_options().context("tree merge options")?;
    let mut outcome = r
        .merge_trees(
            base,
            parse_oid(onto_tree)?,
            theirs,
            Default::default(),
            options,
        )
        .with_context(|| format!("re-apply `{sha}`"))?;
    let unresolved = gix::merge::tree::TreatAsUnresolved::git();
    if outcome.has_unresolved_conflicts(unresolved) {
        let mut paths: Vec<String> = outcome
            .conflicts
            .iter()
            .filter(|c| c.is_unresolved(unresolved))
            .flat_map(|c| {
                [
                    c.ours.location().to_string(),
                    c.theirs.location().to_string(),
                ]
            })
            .collect();
        paths.sort();
        paths.dedup();
        return Ok(Replayed::Conflicts(paths));
    }
    Ok(Replayed::Tree(
        outcome
            .tree
            .write()
            .with_context(|| format!("write the tree `{sha}` re-applies to"))?
            .detach()
            .to_string(),
    ))
}

/// A commit of `tree` on `parent` (`None`: a root commit), authored and
/// committed by the configured identity now.
pub fn commit_new(
    repo: &Path,
    tree_sha: &str,
    parent: Option<&str>,
    message: &str,
) -> anyhow::Result<String> {
    let r = open(repo)?;
    let author = ambient_committer(&r)?;
    let committer = author.clone();
    write_commit(&r, tree_sha, parent, author, committer, message.into())
}

/// A scratch index file in the worktree's git directory, removed on drop.
pub struct ScratchIndex(std::path::PathBuf);

impl ScratchIndex {
    fn new(repo: &Path) -> anyhow::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = crate::git_io::git_dir(repo)?;
        Ok(Self(dir.join(format!(
            "clank-scratch-{}-{}.index",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))))
    }

    fn git(&self, repo: &Path, args: &[&str]) -> anyhow::Result<proc_run::Output> {
        output(
            git(repo).args(args).env("GIT_INDEX_FILE", &self.0),
            GIT_HOOKED_BUDGET,
        )
        .with_context(|| format!("spawning git {}", args.join(" ")))
    }

    fn git_ok(&self, repo: &Path, args: &[&str]) -> anyhow::Result<String> {
        let out = self.git(repo, args)?;
        if !out.status.success() {
            anyhow::bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

impl Drop for ScratchIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("index.lock"));
    }
}

/// The tree of the worktree's tracked state: the index, with every
/// tracked file's working-tree content (or its deletion) staged over
/// it. Untracked and ignored files are never in it, and the real index
/// is not touched. Why not gix: staging working-tree content needs
/// git's clean filters, fileMode and autocrlf handling, which `git add
/// -u` applies.
pub fn tracked_tree(repo: &Path) -> anyhow::Result<String> {
    let scratch = ScratchIndex::new(repo)?;
    let real = crate::git_io::git_dir(repo)?.join("index");
    match std::fs::copy(&real, &scratch.0) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("copying `{}`", real.display())),
    }
    scratch.git_ok(repo, &["add", "-u"])?;
    scratch.git_ok(repo, &["write-tree"])
}

/// What [`move_worktree`] did.
pub enum Moved {
    /// The working tree is at the new tree, and this index describes it.
    Done(ScratchIndex),
    /// A dry run found nothing in the way.
    Clear,
    /// Nothing was written: git's own lines naming each path in the way.
    Refused(Vec<String>),
    /// The check passed but writing failed part way (a filter, the disk,
    /// a permission): some paths may be moved and some not.
    Partial(Vec<String>),
}

/// Move the working tree from `from_tree` to `to_tree`, touching only
/// the paths that differ, as `git checkout` does: every path is
/// verified before any is written, and a tracked path whose disk content
/// is not `from_tree`'s, or an untracked or ignored entry the move would
/// overwrite or remove, refuses the whole move. A write that fails after
/// that check passed is [`Moved::Partial`]. `dry` only verifies. The
/// real index is not touched; [`install_index`] installs the one this
/// returns. Why not gix: it has no two-tree checkout with git's
/// up-to-date and untracked-overwrite checks.
pub fn move_worktree(
    repo: &Path,
    from_tree: &str,
    to_tree: &str,
    dry: bool,
) -> anyhow::Result<Moved> {
    let scratch = ScratchIndex::new(repo)?;
    scratch.git_ok(repo, &["read-tree", from_tree])?;
    // Matching the disk is what makes an unchanged path up to date; a
    // path that does not match stays stale, and that is the refusal.
    let _ = scratch.git(repo, &["update-index", "-q", "--refresh"])?;
    // The check alone first: only its refusal proves nothing was written.
    let checked = scratch.git(repo, &["read-tree", "-m", "-u", "-n", from_tree, to_tree])?;
    if !checked.status.success() {
        return Ok(Moved::Refused(said(&checked)));
    }
    if dry {
        return Ok(Moved::Clear);
    }
    let out = scratch.git(repo, &["read-tree", "-m", "-u", from_tree, to_tree])?;
    if !out.status.success() {
        return Ok(Moved::Partial(said(&out)));
    }
    Ok(Moved::Done(scratch))
}

fn said(out: &proc_run::Output) -> Vec<String> {
    let mut lines: Vec<String> = String::from_utf8_lossy(&out.stderr)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "Aborting")
        .map(|l| l.trim_start_matches("error: ").to_string())
        .collect();
    if lines.is_empty() {
        lines.push(format!("git read-tree exited {:?}", out.status.code()));
    }
    lines
}

/// Git's own lock on the worktree's HEAD, held so that nothing can
/// switch, attach or detach HEAD meanwhile: any git command that would
/// fails to take it. Dropped, it is released and HEAD is unchanged;
/// [`HeadLock::commit`] writes a detached HEAD set by
/// [`HeadLock::point_at`].
pub struct HeadLock {
    head: std::path::PathBuf,
    lock: std::path::PathBuf,
    pending: Option<String>,
    released: bool,
}

impl HeadLock {
    pub fn take(repo: &Path) -> anyhow::Result<Self> {
        let dir = crate::git_io::git_dir(repo)?;
        let lock = dir.join("HEAD.lock");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .with_context(|| {
                format!(
                    "HEAD is locked (`{}` exists): another git command is running",
                    lock.display()
                )
            })?;
        Ok(Self {
            head: dir.join("HEAD"),
            lock,
            pending: None,
            released: false,
        })
    }

    /// Whether HEAD is attached to `binding`, or with `None` detached at
    /// `commit`.
    pub fn names(&self, binding: Option<&str>, commit: &str) -> anyhow::Result<bool> {
        let head = std::fs::read_to_string(&self.head)
            .with_context(|| format!("reading `{}`", self.head.display()))?;
        let head = head.trim();
        Ok(match binding {
            Some(name) => head.strip_prefix("ref:").map(str::trim) == Some(name),
            None => head == commit,
        })
    }

    /// Detach HEAD at `commit` once [`HeadLock::commit`] runs.
    pub fn point_at(&mut self, commit: &str) {
        self.pending = Some(commit.to_string());
    }

    pub fn commit(mut self) -> anyhow::Result<()> {
        use std::io::Write as _;
        if let Some(commit) = self.pending.take() {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&self.lock)
                .with_context(|| format!("writing `{}`", self.lock.display()))?;
            file.write_all(format!("{commit}\n").as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&self.lock, &self.head)
                .with_context(|| format!("moving HEAD to {commit}"))?;
        } else {
            let _ = std::fs::remove_file(&self.lock);
        }
        self.released = true;
        Ok(())
    }
}

impl Drop for HeadLock {
    fn drop(&mut self) {
        if !self.released {
            let _ = std::fs::remove_file(&self.lock);
        }
    }
}

/// Make `prepared` the worktree's index, under git's own `index.lock`,
/// but only while the index is still the one `expected` digests (see
/// [`crate::git_io::index_digest_at`]). `Ok(false)`: someone changed
/// the index meanwhile, and it was left as they made it.
pub fn install_index(
    repo: &Path,
    prepared: ScratchIndex,
    expected: Option<&str>,
) -> anyhow::Result<bool> {
    use std::io::Write as _;
    let dir = crate::git_io::git_dir(repo)?;
    let index = dir.join("index");
    let lock = dir.join("index.lock");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .with_context(|| format!("taking `{}`", lock.display()))?;
    let release = |e: anyhow::Error| {
        let _ = std::fs::remove_file(&lock);
        e
    };
    let now = crate::git_io::index_digest_at(repo).map_err(|e| release(e.into()))?;
    if now.as_deref() != expected {
        let _ = std::fs::remove_file(&lock);
        return Ok(false);
    }
    let bytes = std::fs::read(&prepared.0).map_err(|e| release(e.into()))?;
    file.write_all(&bytes).map_err(|e| release(e.into()))?;
    file.sync_all().map_err(|e| release(e.into()))?;
    std::fs::rename(&lock, &index).map_err(|e| release(e.into()))?;
    Ok(true)
}

/// The empty tree, written so a commit can name it.
pub fn empty_tree(repo: &Path) -> anyhow::Result<String> {
    let r = open(repo)?;
    Ok(r.write_object(gix::objs::Tree::empty())
        .context("write the empty tree")?
        .detach()
        .to_string())
}

/// [`strip_tree`] for a tree rather than a commit's.
pub fn strip_tree_id(
    repo: &Path,
    tree_sha: &str,
    strip_paths: &[String],
) -> anyhow::Result<String> {
    let r = open(repo)?;
    let mut editor = r
        .edit_tree(parse_oid(tree_sha)?)
        .with_context(|| format!("edit tree `{tree_sha}`"))?;
    for path in strip_paths {
        editor
            .remove(path.as_str())
            .with_context(|| format!("strip `{path}`"))?;
    }
    Ok(editor
        .write()
        .context("write stripped tree")?
        .detach()
        .to_string())
}

/// Write a commit that REPLAYS `<original_sha>`'s identity onto a new
/// `tree_sha` + `parent`: the original AUTHOR is preserved exactly,
/// the COMMITTER is the ambient configured identity + now (a rewrite
/// is a fresh commit event), and the original message is kept verbatim.
pub fn replay_commit(
    repo: &Path,
    original_sha: &str,
    tree_sha: &str,
    parent: Option<&str>,
) -> anyhow::Result<String> {
    let r = open(repo)?;
    let orig = r
        .find_commit(parse_oid(original_sha)?)
        .with_context(|| format!("find commit `{original_sha}`"))?;
    let author = orig
        .author()
        .with_context(|| format!("author of `{original_sha}`"))?
        .to_owned()?;
    let message = orig
        .message_raw()
        .with_context(|| format!("message of `{original_sha}`"))?
        .to_owned();
    let committer = ambient_committer(&r)?;
    write_commit(&r, tree_sha, parent, author, committer, message)
}

/// Write a SQUASH commit: `<source_sha>`'s AUTHOR is preserved, the
/// COMMITTER is the configured identity with its DATE PINNED to the
/// author date (so re-squashing reproduces the same sha —
/// idempotent), and `message` is the supplied summary.
pub fn squash_commit(
    repo: &Path,
    source_sha: &str,
    tree_sha: &str,
    parent: Option<&str>,
    message: &[u8],
) -> anyhow::Result<String> {
    let r = open(repo)?;
    let source = r
        .find_commit(parse_oid(source_sha)?)
        .with_context(|| format!("find commit `{source_sha}`"))?;
    let author = source
        .author()
        .with_context(|| format!("author of `{source_sha}`"))?
        .to_owned()?;
    // Configured committer, but with its date pinned to the author
    // date (gix::date::Time is Copy, so reusing it leaves `author`
    // intact for the move below).
    let cfg = ambient_committer(&r)?;
    let committer = gix::actor::Signature {
        name: cfg.name,
        email: cfg.email,
        time: author.time,
    };
    write_commit(&r, tree_sha, parent, author, committer, message.into())
}

/// Write a commit that must NOT reproduce `source_sha`, even when tree,
/// parent, author and message are all unchanged.
///
/// [`squash_commit`] pins the committer date to the author date so
/// re-squashing is idempotent — which means rewriting one of its own
/// commits with the same message yields a byte-identical object and the
/// SAME sha. That is correct for squashing and wrong for `rereview`,
/// whose entire purpose is to mint a fresh review target.
///
/// The committer date is therefore derived from the SOURCE's, not from
/// the wall clock: `max(now, source.committer.time + 1s)`. Ambient-now
/// alone collides at one-second resolution, and a caller that then
/// checked for equality would turn a rare silent no-op into a rare
/// spurious failure. Deriving it makes the new object differ by
/// construction, so two rewrites back to back both succeed.
pub fn recommit_distinct(
    repo: &Path,
    source_sha: &str,
    tree_sha: &str,
    parent: Option<&str>,
    message: &[u8],
) -> anyhow::Result<String> {
    let r = open(repo)?;
    let source = r
        .find_commit(parse_oid(source_sha)?)
        .with_context(|| format!("find commit `{source_sha}`"))?;
    let author = source
        .author()
        .with_context(|| format!("author of `{source_sha}`"))?
        .to_owned()?;
    let prev = source
        .committer()
        .with_context(|| format!("committer of `{source_sha}`"))?
        .time()
        .context("committer time")?;
    let cfg = ambient_committer(&r)?;
    let seconds = cfg.time.seconds.max(prev.seconds + 1);
    let committer = gix::actor::Signature {
        name: cfg.name,
        email: cfg.email,
        time: gix::date::Time {
            seconds,
            ..cfg.time
        },
    };
    write_commit(&r, tree_sha, parent, author, committer, message.into())
}

/// Write THE finalize commit for `stem` as a DANGLING object: `head_sha`'s
/// tree with `.clank/plans/<stem>.md` MOVED to `.clank/finished/<stem>.md`
/// (same blob; an empty blob when the plan file is absent — the empty-marker
/// fallback), parent = `head_sha`, ambient identity, `message`.
///
/// This is the ONE builder for finalize commits (ruthless 3bd7882): the live
/// `finish` refs the returned commit; `--dry-run` leaves it dangling and previews
/// over it. One implementation, so preview and execution cannot drift.
/// Building from HEAD's tree (not the index) also means unrelated STAGED
/// changes are never swept into the finalize commit.
pub fn write_finalize_commit(
    repo: &Path,
    head_sha: &str,
    stem: &str,
    message: &str,
) -> anyhow::Result<String> {
    let r = open(repo)?;
    let tree_id = r
        .find_commit(parse_oid(head_sha)?)
        .with_context(|| format!("find commit `{head_sha}`"))?
        .tree_id()
        .with_context(|| format!("tree of `{head_sha}`"))?;
    let plan_rel = crate::init_facts::plan_md_rel(stem);
    let finished_rel = crate::init_facts::finished_md_rel(stem);
    let blob = match r
        .find_tree(tree_id)
        .context("find head tree")?
        .lookup_entry_by_path(&plan_rel)
        .with_context(|| format!("lookup `{plan_rel}`"))?
    {
        Some(entry) => entry.oid().to_owned(),
        None => r
            .write_blob([])
            .context("write empty marker blob")?
            .detach(),
    };
    let mut editor = r
        .edit_tree(tree_id)
        .with_context(|| format!("edit tree of `{head_sha}`"))?;
    editor
        .remove(plan_rel.as_str())
        .with_context(|| format!("remove `{plan_rel}`"))?;
    editor
        .upsert(
            finished_rel.as_str(),
            gix::object::tree::EntryKind::Blob,
            blob,
        )
        .with_context(|| format!("add `{finished_rel}`"))?;
    let new_tree = editor.write().context("write finalize-preview tree")?;
    let sig = ambient_committer(&r)?;
    write_commit(
        &r,
        &new_tree.detach().to_string(),
        Some(head_sha),
        sig.clone(),
        sig,
        message.into(),
    )
}

/// The configured committer identity (config name/email + now), as an
/// owned signature. Errors when no identity is configured.
fn ambient_committer(r: &gix::Repository) -> anyhow::Result<gix::actor::Signature> {
    Ok(r.committer()
        .ok_or_else(|| anyhow::anyhow!("no committer identity (set user.name / user.email)"))?
        .context("committer time")?
        .to_owned()?)
}

fn write_commit(
    r: &gix::Repository,
    tree_sha: &str,
    parent: Option<&str>,
    author: gix::actor::Signature,
    committer: gix::actor::Signature,
    message: gix::bstr::BString,
) -> anyhow::Result<String> {
    let parents = parent.map(parse_oid).transpose()?.into_iter().collect();
    let commit = gix::objs::Commit {
        tree: parse_oid(tree_sha)?,
        parents,
        author,
        committer,
        encoding: None,
        message,
        extra_headers: Vec::new(),
    };
    Ok(r.write_object(&commit)
        .context("write commit")?
        .detach()
        .to_string())
}

/// Precondition for [`update_ref`] — clank-native so callers never
/// touch gix's `PreviousValue`.
pub enum ExpectedRef {
    /// The ref must NOT already exist (atomic create-or-fail).
    CreateOnly,
    /// The ref must currently point at this sha — refuse if it moved.
    Match(String),
    /// No precondition — set the ref unconditionally.
    Any,
}

/// Point `full_name` (e.g. `refs/heads/foo`) at `new_sha` under the
/// `expected` precondition — gix's atomic ref transaction, replacing
/// `git update-ref <ref> <new> <old>`. Errors on a precondition
/// mismatch (ref exists / moved).
pub fn update_ref(
    repo: &Path,
    full_name: &str,
    new_sha: &str,
    expected: ExpectedRef,
) -> anyhow::Result<()> {
    use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
    let previous = match expected {
        ExpectedRef::CreateOnly => PreviousValue::MustNotExist,
        ExpectedRef::Match(old) => {
            PreviousValue::MustExistAndMatch(gix::refs::Target::Object(parse_oid(&old)?))
        }
        ExpectedRef::Any => PreviousValue::Any,
    };
    let r = open(repo)?;
    let edit = RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "clank rewrite".into(),
            },
            expected: previous,
            new: gix::refs::Target::Object(parse_oid(new_sha)?),
        },
        name: full_name
            .try_into()
            .with_context(|| format!("ref name `{full_name}`"))?,
        deref: false,
    };
    r.edit_reference(edit)
        .with_context(|| format!("update `{full_name}`"))?;
    Ok(())
}

/// Delete `full_name` — gix ref transaction, replacing `git
/// update-ref -d <ref>`. Errors if the ref doesn't exist.
pub fn delete_ref(repo: &Path, full_name: &str) -> anyhow::Result<()> {
    delete_ref_at(repo, full_name, None)
}

/// The same, but only if the ref still points where the caller last
/// saw it — `git update-ref -d <ref> <oldvalue>`.
///
/// `None` deletes whatever is there. `Some(sha)` makes the delete a
/// COMPARE-AND-DELETE, which is the only way a caller that looked at a
/// ref and then decided to delete it can be sure it is deleting the
/// thing it looked at. Checking the target first and deleting after is
/// not the same operation: the window between them is exactly where a
/// concurrent writer replaces the ref (codex on 18c3fd1).
pub fn delete_ref_at(repo: &Path, full_name: &str, expect: Option<&str>) -> anyhow::Result<()> {
    use gix::refs::transaction::{Change, PreviousValue, RefEdit, RefLog};
    let r = open(repo)?;
    let expected = match expect {
        None => PreviousValue::Any,
        Some(sha) => PreviousValue::MustExistAndMatch(gix::refs::Target::Object(
            gix::ObjectId::from_hex(sha.as_bytes())
                .with_context(|| format!("expected target `{sha}`"))?,
        )),
    };
    let edit = RefEdit {
        change: Change::Delete {
            expected,
            log: RefLog::AndReference,
        },
        name: full_name
            .try_into()
            .with_context(|| format!("ref name `{full_name}`"))?,
        deref: false,
    };
    r.edit_reference(edit)
        .with_context(|| format!("delete `{full_name}`"))?;
    Ok(())
}

// ── subprocess mutations ──
// gix can't (yet) do these — worktree management, network fetch,
// working-tree checkout/cherry-pick, and the index/commit operations
// the history-rewrite engine drives. They stay `git` subprocesses, but
// live HERE behind the boundary so callers never spawn `git` directly.

/// Run `git -C <repo> <args>`, erroring on non-zero exit. PRIVATE — the
/// shared spawn helper for the typed operations below; callers use the
/// typed fns so they never construct raw git argv (gix-not-git-gate).
fn run(repo: &Path, args: &[&str]) -> anyhow::Result<()> {
    let status = on_the_terminal(run_spec(repo, args))
        .with_context(|| format!("spawning git {}", args.join(" ")))?;
    if !status.success() {
        anyhow::bail!(
            "git {} failed (exit {})",
            args.join(" "),
            status.code().unwrap_or(-1)
        );
    }
    Ok(())
}

/// [`run`]'s command: the terminal's own stdio, which user hooks may
/// use, in the terminal's process group.
fn run_spec(repo: &Path, args: &[&str]) -> Spec {
    git(repo)
        .args(args)
        .stdin(Stdin::Inherit)
        .stdout(Out::Inherit)
        .stderr(Out::Inherit)
        .group(Group::Inherit)
}

fn on_the_terminal(spec: Spec) -> anyhow::Result<std::process::ExitStatus> {
    let _permit = crate::upgrade::writing()?;
    Ok(proc_run::run_blocking(spec, GIT_HOOKED_BUDGET)?.status)
}

/// `git reset --hard --quiet <rev>` — re-sync the worktree to `rev`. A
/// worktree-state checkout whose exact gitignore/fileMode/autocrlf
/// semantics must match git's, so it stays a subprocess.
/// Cherry-pick `shas` (in order) into the index/worktree WITHOUT
/// committing (`-n`) — the accumulation primitive behind pick's
/// squash/purge modes. Verified against live git
/// (pick-purge-and-squash study): git natively accepts a multi-commit
/// `-n` sequence AND stacks further `-n` picks onto an already-staged
/// index, and a mid-sequence conflict leaves git's cherry-pick state
/// where `--abort` restores the PRE-SEQUENCE state. Returns false on
/// conflict (state left for the user, same contract as
/// [`cherry_pick`]). Why not gix: gix has no cherry-pick; the 3-way
/// merge orchestration is exactly what the subprocess provides.
pub fn cherry_pick_no_commit(repo: &Path, shas: &[&str]) -> anyhow::Result<bool> {
    let status = on_the_terminal(
        git(repo)
            .args(["cherry-pick", "-n"])
            .args(shas)
            .stdin(Stdin::Inherit)
            .stdout(Out::Inherit)
            .stderr(Out::Inherit),
    )
    .context("spawning git cherry-pick -n")?;
    Ok(status.success())
}

/// The tree of the CURRENT index (`git write-tree`). Why not gix:
/// writing a tree from the live on-disk index (with whatever
/// extensions a cherry-pick left in it) is the subprocess's job; gix's
/// index-to-tree write path isn't proven on linked worktrees.
pub fn write_index_tree(repo: &Path) -> anyhow::Result<String> {
    let out = output(git(repo).arg("write-tree"), GIT_HOOKED_BUDGET)
        .context("spawning git write-tree")?;
    if !out.status.success() {
        anyhow::bail!(
            "git write-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Create a repository whose work tree is `dir`, with no commit and no
/// remote. Not gix: `git init` applies the user's `init.*` config (the
/// default branch) and template directory, which gix's init does not.
pub fn init_repo(dir: &Path) -> anyhow::Result<()> {
    run(dir, &["init", "--quiet"])
}

pub fn reset_hard(repo: &Path, rev: &str) -> anyhow::Result<()> {
    run(repo, &["reset", "--hard", "--quiet", rev])
}

/// `git rm --cached -q -- <pathspec>` — drop a path from the index only
/// (used by `purge --amend` to strip Clank artifacts from HEAD's tree).
pub fn remove_cached(repo: &Path, pathspec: &str) -> anyhow::Result<()> {
    run(repo, &["rm", "--cached", "-q", "--", pathspec])
}

/// `git rm --quiet --force -- <pathspec>` — remove a tracked path from
/// both index and worktree.
pub fn remove_path(repo: &Path, pathspec: &str) -> anyhow::Result<()> {
    run(repo, &["rm", "--quiet", "--force", "--", pathspec])
}

/// `git add -- <pathspec>` — stage a path.
pub fn stage(repo: &Path, pathspec: &str) -> anyhow::Result<()> {
    run(repo, &["add", "--", pathspec])
}

/// `git commit --quiet -m <msg>`, optionally `--amend`. Commits the
/// staged index (no pathspec).
pub fn commit(repo: &Path, msg: &str, amend: bool) -> anyhow::Result<()> {
    let mut args = vec!["commit", "--quiet", "-m", msg];
    if amend {
        args.push("--amend");
    }
    run(repo, &args)
}

/// Commit exactly `paths` of the work tree on HEAD as `who`, each added
/// even where an ignore rule would leave it out: the new HEAD. Why not
/// gix: staging work-tree files needs git's clean filters, fileMode and
/// autocrlf handling, which `git add` applies.
pub fn commit_paths_as(
    repo: &Path,
    paths: &[&str],
    message: &str,
    who: &crate::git_io::Ident,
) -> anyhow::Result<String> {
    let mut add = vec!["add", "--force", "--"];
    add.extend_from_slice(paths);
    run(repo, &add)?;
    let spec = run_spec(repo, &["commit", "--quiet", "-m", message])
        .env("GIT_AUTHOR_NAME", &who.name)
        .env("GIT_AUTHOR_EMAIL", &who.email)
        .env("GIT_COMMITTER_NAME", &who.name)
        .env("GIT_COMMITTER_EMAIL", &who.email);
    let status = on_the_terminal(spec).context("spawning git commit")?;
    anyhow::ensure!(
        status.success(),
        "git commit failed (exit {})",
        status.code().unwrap_or(-1)
    );
    crate::git_io::rev_parse_head(repo)?
        .map(|sha| sha.to_string())
        .ok_or_else(|| anyhow::anyhow!("git commit left {} with no HEAD", repo.display()))
}

/// `git commit --quiet -- <pathspec> -m <msg>` — commit exactly the
/// given path (used to promote a queued plan file).
pub fn commit_pathspec(repo: &Path, pathspec: &str, msg: &str) -> anyhow::Result<()> {
    run(repo, &["commit", "--quiet", pathspec, "-m", msg])
}

/// `git commit --amend --no-edit --allow-empty` — re-commit HEAD's
/// (possibly now-empty) tree keeping its message, after an index edit.
pub fn amend_no_edit(repo: &Path) -> anyhow::Result<()> {
    run(repo, &["commit", "--amend", "--no-edit", "--allow-empty"])
}

/// `git clone --quiet <source> <dest>` then `git -C <dest> checkout
/// --quiet -b <name> <base_sha>` — a full LOCAL clone (independent
/// config/remotes; `origin` = the source path) pinned to a branch at
/// an explicit sha. gix has a clone API, but the local-transport
/// clone + fresh-checkout path isn't proven here yet; subprocess
/// like [`worktree_add`].
pub fn clone_local(source: &Path, dest: &Path, name: &str, base_sha: &str) -> anyhow::Result<()> {
    let out = output(
        Spec::new("git")
            .args(["clone", "--quiet"])
            .arg(source)
            .arg(dest),
        GIT_HOOKED_BUDGET,
    )
    .context("spawning git clone")?;
    if !out.status.success() {
        anyhow::bail!(
            "git clone failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let out = output(
        git(dest).args(["checkout", "--quiet", "-b", name, base_sha]),
        GIT_HOOKED_BUDGET,
    )
    .context("spawning git checkout in the clone")?;
    if !out.status.success() {
        // This call created `dest` (the caller cloned into a path it
        // verified absent) — remove it, or the next invocation finds
        // a descriptor-less foreign dir and can never retry.
        let _ = std::fs::remove_dir_all(dest);
        anyhow::bail!(
            "git checkout -b {name} {base_sha} failed in the clone (is the base \
             reachable from the main repo's refs? a detached or unpushed-ref base \
             can't ride a clone; the partial clone was removed): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// `git worktree add -b <name> <dest> <base>` — gix has no worktree
/// creation.
pub fn worktree_add(source: &Path, name: &str, dest: &Path, base: &str) -> anyhow::Result<()> {
    let out = output(
        git(source)
            .args(["worktree", "add", "-b", name])
            .arg(dest)
            .arg(base),
        GIT_HOOKED_BUDGET,
    )
    .context("spawning git worktree add")?;
    if !out.status.success() {
        anyhow::bail!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Raw `git worktree list --porcelain` stdout — callers parse the
/// `worktree <path>` lines. gix's linked-worktree enumeration is
/// insufficient, so this stays git.
/// `git worktree remove` — deletes the worktree directory and
/// deregisters it, KEEPING the branch (which lives in the source ref
/// store). gix cannot manage linked worktrees, so this stays git.
///
/// git refuses a dirty worktree on its own; `force` passes that
/// through, so callers get git's guard for free even when their own
/// checks are bypassed.
pub fn worktree_remove(repo: &Path, path: &Path, force: bool) -> anyhow::Result<()> {
    let mut spec = git(repo).args(["worktree", "remove"]);
    if force {
        spec = spec.arg("--force");
    }
    let out = output(spec.arg(path), GIT_HOOKED_BUDGET).context("spawning git worktree remove")?;
    if !out.status.success() {
        anyhow::bail!(
            "git worktree remove failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

pub fn worktree_list_porcelain(repo: &Path) -> anyhow::Result<String> {
    let out = output(
        git(repo).args(["worktree", "list", "--porcelain"]),
        GIT_HOOKED_BUDGET,
    )
    .context("spawning git worktree list")?;
    if !out.status.success() {
        anyhow::bail!(
            "`git worktree list` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `git fetch origin <refspec>`. gix CAN fetch, but only with its
/// network+TLS features (a real dependency/binary-size cost) AND
/// explicit credential-helper wiring; the subprocess inherits the
/// user's git credentials for free. So this is a deliberate cost/auth
/// call, not a gix limitation — reconsiderable if we take on gix net.
pub fn fetch_refspec(source: &Path, refspec: &str) -> anyhow::Result<()> {
    let out = output(
        git(source).args(["fetch", "origin", refspec]),
        GIT_FETCH_BUDGET,
    )
    .context("spawning git fetch")?;
    if !out.status.success() {
        anyhow::bail!(
            "`git fetch origin {refspec}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// `git checkout -b <branch> <sha>` — working-tree checkout stays git.
pub fn checkout_new_branch(repo: &Path, branch: &str, sha: &str) -> anyhow::Result<()> {
    let out = output(
        git(repo).args(["checkout", "-b", branch, sha]),
        GIT_HOOKED_BUDGET,
    )
    .context("spawning git checkout")?;
    if !out.status.success() {
        anyhow::bail!(
            "git checkout failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// `git cherry-pick --allow-empty <sha>`. Returns `false` on conflict
/// (git leaves the cherry-pick in progress for the caller to resolve),
/// `true` on success. Working-tree replay stays git.
pub fn cherry_pick(repo: &Path, sha: &str) -> anyhow::Result<bool> {
    let status = on_the_terminal(
        git(repo)
            .args(["cherry-pick", "--allow-empty", sha])
            .stdin(Stdin::Inherit)
            .stdout(Out::Inherit)
            .stderr(Out::Inherit),
    )
    .context("spawning git cherry-pick")?;
    Ok(status.success())
}

/// One commit's line in a [`rebase_dropping`] todo.
pub enum RebaseStep<'a> {
    Drop { sha: &'a str, subject: &'a str },
    Pick { sha: &'a str, subject: &'a str },
}

/// The todo [`rebase_dropping`] hands git: each step in order, and after
/// every pick an `exec` that removes `strip_paths` (literal paths, never
/// patterns) from the index and worktree and, if that changed anything,
/// amends the picked commit, keeping it even if that leaves it empty.
/// With `first_pick_is_root`, the first pick is made a root commit first.
/// The `exec` lines are self-contained, so a `git rebase --continue` run
/// any time later still finishes them.
pub fn drop_rebase_todo(
    steps: &[RebaseStep<'_>],
    strip_paths: &[String],
    first_pick_is_root: bool,
) -> String {
    use crate::shell_quote::shell_quote;
    let quoted: Vec<String> = strip_paths.iter().map(|p| shell_quote(p)).collect();
    // git's own post-rewrite run maps a picked commit to the commit it
    // made, which may be from before an `exec` replaced it (it is after a
    // `--continue`), so each replacement reports the original's final
    // commit itself. Only a replacement that happens does, or the hook
    // would run once per commit.
    let report = |sha: &str| {
        format!(
            "echo \"{sha} $(git rev-parse HEAD)\" | git hook run --ignore-missing \
             --to-stdin=/dev/stdin post-rewrite -- rebase"
        )
    };
    let mut todo = String::new();
    let mut root_pending = first_pick_is_root;
    for step in steps {
        match step {
            RebaseStep::Drop { sha, subject } => {
                todo.push_str(&format!("drop {sha} {subject}\n"));
            }
            RebaseStep::Pick { sha, subject } => {
                todo.push_str(&format!("pick {sha} {subject}\n"));
                if std::mem::take(&mut root_pending) {
                    // `--root` picks onto a placeholder empty commit of
                    // git's, which it drops only when that first pick
                    // applies cleanly; one committed by `--continue`
                    // keeps it as a parent. The rewrite removes just the
                    // header's parent line, so author, committer and
                    // message survive byte for byte.
                    todo.push_str(&format!(
                        "exec if git rev-parse -q --verify HEAD^ >/dev/null; then git reset -q \
                         --soft \"$(git cat-file commit HEAD | sed '2{{/^parent /d;}}' | git \
                         hash-object -t commit -w --stdin)\" && {}; fi\n",
                        report(sha),
                    ));
                }
                if strip_paths.is_empty() {
                    continue;
                }
                todo.push_str(&format!(
                    "exec git --literal-pathspecs rm -q -f --ignore-unmatch -- {} && {{ git diff \
                     --cached --quiet || {{ git commit -q --amend --no-edit --allow-empty \
                     --no-verify --no-post-rewrite && {}; }}; }}\n",
                    quoted.join(" "),
                    report(sha),
                ));
            }
        }
    }
    todo
}

/// `git rm -q -f --ignore-unmatch -- <paths>`, each path literal rather
/// than a pattern: remove it from the index and worktree, resolving a
/// conflict on it as a deletion; a path that is not tracked is skipped.
pub fn remove_paths_if_tracked(repo: &Path, paths: &[String]) -> anyhow::Result<()> {
    let mut args = vec![
        "--literal-pathspecs",
        "rm",
        "-q",
        "-f",
        "--ignore-unmatch",
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    run(repo, &args)
}

/// How a [`rebase_dropping`] run ended.
pub enum Rebased {
    Finished,
    /// git stopped with the rebase in progress, for the operator.
    Stopped,
}

/// Run `git rebase --interactive` onto `onto` (`None`: `--root`) with
/// `todo` (from [`drop_rebase_todo`]) as its todo, until it finishes or
/// stops. Every option that could change what the todo means is pinned:
/// no autostash or autosquash, no ref updates, and every commit kept —
/// already empty, made empty, or a cherry-pick of one upstream. Why not
/// gix: it has no rebase, and a stopped one must be git's own state for
/// `git rebase --continue` / `--abort` to take over.
pub fn rebase_dropping(repo: &Path, onto: Option<&str>, todo: &str) -> anyhow::Result<Rebased> {
    let todo_path = crate::git_io::git_dir(repo)?.join("clank-drop-todo");
    std::fs::write(&todo_path, todo).with_context(|| format!("write `{}`", todo_path.display()))?;
    let editor = format!(
        "cp {}",
        crate::shell_quote::shell_quote(&todo_path.to_string_lossy())
    );
    let spec = git(repo)
        .args([
            "rebase",
            "--interactive",
            "--keep-empty",
            "--empty=keep",
            "--reapply-cherry-picks",
            "--no-autostash",
            "--no-autosquash",
            "--no-update-refs",
            "--no-rebase-merges",
        ])
        .arg(onto.unwrap_or("--root"))
        .env("GIT_SEQUENCE_EDITOR", editor);
    let out = output(spec, GIT_HOOKED_BUDGET).context("spawning git rebase");
    let _ = std::fs::remove_file(&todo_path);
    let out = out?;
    if crate::git_io::operation_in_progress_at(repo)? == Some("git rebase") {
        return Ok(Rebased::Stopped);
    }
    if !out.status.success() {
        anyhow::bail!(
            "git rebase failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(Rebased::Finished)
}

#[cfg(test)]
mod tests {
    use crate::proc_run::{Group, Out, Stdin};

    /// User hooks may talk to the terminal, and a terminal job in a
    /// group of its own would be stopped for reading it.
    #[test]
    fn a_git_run_keeps_the_terminals_stdio_and_group() {
        let spec = super::run_spec(std::path::Path::new("/repo"), &["commit"]);
        assert!(matches!(spec.get_stdin(), Stdin::Inherit));
        assert_eq!(spec.get_stdout(), Out::Inherit);
        assert_eq!(spec.get_stderr(), Out::Inherit);
        assert_eq!(spec.get_group(), Group::Inherit);
    }
}
