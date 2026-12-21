//! Operator-facing CLI commands. Clank is daemonless: each
//! subcommand folds the cwd-repo locally (via the sans-io fold in
//! `clank-core::repo_state`), projects a typed preview (see
//! `crate::preview`), and only then performs mutations via local
//! `git` subprocess calls and direct filesystem writes. The
//! preview is the contract every mutation runs against — it makes
//! "what would happen" inspectable before "do it" runs.

use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

pub(crate) mod acp;
pub mod agent;
mod agent_bind;
pub mod agent_loop;
pub(crate) mod agent_model;
pub(crate) mod agent_state;
pub(crate) mod agy_asking;
pub(crate) mod agy_fork;
pub(crate) mod agy_hook;
pub(crate) mod agy_launch;
pub(crate) mod agy_permission;
pub(crate) mod agy_setup;
pub mod as_cmd;
pub mod attend;
pub(crate) mod attend_child;
pub mod auto;
pub mod block;
mod claude_trust;
pub mod close;
pub(crate) mod codex_chat;
pub(crate) mod codex_interrupt;
pub mod command;
pub mod command_source;
pub(crate) mod composer;
pub mod config;
pub mod diff;
pub mod docs;
pub mod doctor;
pub(crate) mod event_interrupt;
pub(crate) mod event_source;
pub mod events;
pub mod export;
pub mod feedback;
pub mod finish;
pub mod fork;
pub(crate) mod fork_child;
pub mod github;
pub(crate) mod grok_hook;
pub(crate) mod grok_launch;
pub(crate) mod grok_setup;
pub(crate) mod handoff_hook;
pub(crate) mod hook_handoff;
pub(crate) mod hook_owner;
pub mod html;
pub mod html_highlight;
pub mod init;
#[cfg(test)]
pub mod js_guard;
pub(crate) mod ledger;
pub mod licenses;
pub mod log;
pub(crate) mod message;
pub mod monitor;
pub mod nudge;
pub(crate) mod nudge_log;
pub mod open_zellij;
pub(crate) mod opencode_fork;
pub(crate) mod opencode_launch;
pub mod opencode_session;
mod owned_callback;
pub mod pane_input;
pub(crate) mod pane_owners;
pub(crate) mod pane_target;
pub mod pick;
pub(crate) mod plan_mutation;
pub mod plan_resolve;
pub(crate) mod presentation;
pub(crate) mod prompt_record;
pub mod purge;
pub(crate) mod purge_drop;
pub(crate) mod question_hook;
pub(crate) mod question_state;
pub mod queue;
pub(crate) mod recovery;
pub(crate) mod recovery_hook;
pub(crate) mod remote_control;
pub mod rereview;
pub(crate) mod resume;
pub mod rewire;
pub mod rewrite;
pub mod run;
pub mod send;
pub(crate) mod session_holder;
pub mod setup;
pub(crate) mod source_diagnostic;
pub mod source_group;
pub(crate) mod source_ids;
pub(crate) mod source_status;
pub mod spawn;
pub(crate) mod start_check;
pub mod stash;
pub(crate) mod stash_txn;
pub mod status;
pub(crate) mod status_tui;
pub(crate) mod status_watch;
pub mod stop_hook;
pub mod team;
pub mod teams_config;
pub(crate) mod term;
#[cfg(feature = "test-runtime")]
#[doc(hidden)]
pub mod test_support;
pub(crate) mod timer_source;
pub(crate) mod turn_child;
pub(crate) mod turn_custody;
pub(crate) mod turn_wire;
pub mod unfinish;
pub mod user_command;
pub mod wait;
mod wake_receipt;
pub(crate) mod wake_render;
pub(crate) mod wake_repeat;
pub(crate) mod watch_store;
pub(crate) mod web;
pub(crate) mod zellij_endpoint;

#[derive(Args, Debug)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub command: Option<ConfigKey>,
    #[arg(long, value_name = "PATH", global = true)]
    pub repo: Option<PathBuf>,
    #[arg(short = 'j', long, global = true)]
    pub json: bool,
    /// Write to the USER-scope config (`~/.clank/config.json`) instead of the
    /// repo's `.clank/config.json`. Only affects writes; reads always show the
    /// effective merged value (repo shadows user).
    #[arg(long, global = true)]
    pub global: bool,
}

#[derive(Args, Debug)]
pub struct ConfigKeyArgs {
    /// The value to write. Omit it to show the key, its value and where
    /// that value comes from.
    pub value: Option<String>,
}

#[derive(clap::Subcommand, Debug)]
pub enum ConfigKey {
    /// Review commits outside any plan
    ///
    /// bool, default: false.
    #[command(name = "review.adhoc_feedback")]
    ReviewAdhocFeedback(ConfigKeyArgs),
    /// Review a plan's commits
    ///
    /// bool, default: true.
    #[command(name = "review.plan_feedback")]
    ReviewPlanFeedback(ConfigKeyArgs),
    /// Require a [plan] or [misc] commit subject prefix
    ///
    /// bool, default: false.
    #[command(name = "review.require_commit_prefix")]
    ReviewRequireCommitPrefix(ConfigKeyArgs),
    /// Command to run when an agent blocks
    ///
    /// string or null.
    #[command(name = "hooks.blocked")]
    HooksBlocked(ConfigKeyArgs),
    /// Editor that `clank diff` opens
    ///
    /// string or null.
    #[command(name = "diff.editor.command")]
    DiffEditorCommand(ConfigKeyArgs),
    /// Whether `clank diff` waits for the editor
    ///
    /// bool, default: false; `--wait` / `--no-wait` override it.
    #[command(name = "diff.wait")]
    DiffWait(ConfigKeyArgs),
    /// Squash a plan into one commit when it finishes
    ///
    /// Rewrites the current branch in place, so published history changes
    /// if it was already pushed. bool, default: false, though `clank setup`
    /// sets it to true in your user config unless you have set it. `clank
    /// finish --no-squash` skips it for one finish.
    #[command(name = "finish.autosquash")]
    FinishAutosquash(ConfigKeyArgs),
    /// Nudge an agent whose state clank cannot read
    ///
    /// For an agent that owes work but whose record clank cannot read: at
    /// most one nudge per stuck interval. duration (30s, 40m, 1h) or
    /// `off`, default: off.
    #[command(name = "recovery.blind_nudge")]
    RecoveryBlindNudge(ConfigKeyArgs),
    /// Warn when a running turn goes silent
    ///
    /// For an agent that owes work and whose running turn's record has
    /// been silent this long. duration (30s, 40m, 1h) or `off`, default:
    /// 40m.
    #[command(name = "recovery.stall_warn")]
    RecoveryStallWarn(ConfigKeyArgs),
    /// Nudge a stalled agent after its warning
    ///
    /// Once per quiet period, this long after the warning; the nudge may
    /// stop a tool that is still running. duration (30s, 40m, 1h) or
    /// `off`, default: 5m.
    #[command(name = "recovery.stall_nudge")]
    RecoveryStallNudge(ConfigKeyArgs),
}

#[derive(Args, Debug)]
pub struct InitArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// With `--team <name>`: replace an existing VALID repo roster.
    /// Without it, `--team` refuses to clobber a configured repo
    /// roster (run `clank team save <name>` first to keep local
    /// edits). Bare `clank init` ignores this flag.
    #[arg(long)]
    pub force: bool,
    /// Seed this repo's roster from a user-scope team template.
    /// Copies the named template's roster + referenced agent
    /// definitions into `<repo>/.clank/config.json`. The template
    /// must exist in `~/.clank/config.json#/teams`. When omitted, a
    /// repo without a roster is seeded from your team named `default`
    /// if you have one, and otherwise starts with no roster — build one
    /// with `clank agent add` (the first agent becomes master). An
    /// existing roster is never replaced by a bare init.
    #[arg(long, value_name = "NAME")]
    pub team: Option<String>,
}

#[derive(Args, Debug)]
pub struct ExportArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct ForkArgs {
    #[command(subcommand)]
    pub command: ForkCmd,
}

/// `fork` is a NOUN with a lifecycle, not a verb. Every other durable
/// multi-operation noun in this CLI uses subcommands, and the bare
/// positional form made `clank fork list` create a worktree called
/// `list` — a silently successful wrong action (fork-cli-is-a-noun).
#[derive(Subcommand, Debug)]
pub enum ForkCmd {
    /// Fork the team into a linked worktree (or `--clone`).
    Create(ForkCreateArgs),
    /// List this repo's forks.
    List(ForkListArgs),
    /// Remove a fork's worktree or clone.
    Remove(ForkRemoveArgs),
    /// Settle an OpenCode or agy fork whose fork reply was lost
    ///
    /// Run in the fork; it touches only that agent's fork intent.
    Recover(ForkRecoverArgs),
}

#[derive(Args, Debug)]
#[command(group(clap::ArgGroup::new("recovery").required(true).args(["child", "forget"])))]
pub struct ForkRecoverArgs {
    #[arg(value_name = "AGENT")]
    pub label: String,
    /// Adopt this child session (find it with `opencode session list` in
    /// the source repo, or `agy conversations list`). The next `clank agent
    /// start` binds it; an OpenCode child is first moved into the fork and
    /// confirmed there.
    #[arg(long, value_name = "ID")]
    pub child: Option<String>,
    /// Drop the unanswered request so the next start forks afresh. Delete
    /// any stray child the lost request made first.
    #[arg(long)]
    pub forget: bool,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct ForkListArgs {
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct ForkRemoveArgs {
    /// Fork name, resolved through the validated fork identity — never
    /// a path.
    pub name: String,
    /// Override the dirty-state and unreachable-commit refusals. Never
    /// overrides the identity check. For a CLONE this permanently
    /// destroys commits the source cannot reach.
    #[arg(long)]
    pub force: bool,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct ForkCreateArgs {
    /// Worktree name — also the new branch name and the zellij
    /// tab name. Defaults to `pr-<N>` when `--pr` is given.
    #[arg(required_unless_present = "pr")]
    pub name: Option<String>,
    /// Start every agent in a NEW session instead of forking the one
    /// it is in. The orientation prompt still rides along, so a fresh
    /// agent does not start blind.
    ///
    /// Seeds a fork being CREATED. Reopening an existing fork never
    /// re-seeds, with or without this.
    #[arg(long)]
    pub fresh: bool,
    /// Repo to fork from. Defaults to the cwd's git toplevel.
    pub source: Option<PathBuf>,
    /// Fork onto a GitHub PR: fetches `pull/<N>/head`, bases the
    /// worktree on the pinned head sha, and orients the forked
    /// sessions to "reviewing PR #<N>: <title>".
    #[arg(long, value_name = "N", conflicts_with = "branch")]
    pub pr: Option<u32>,
    /// Base the worktree's new branch on this ref instead of
    /// source HEAD (e.g. a fetched PR head).
    #[arg(long, value_name = "REF")]
    pub branch: Option<String>,
    /// Worktree destination. Defaults to
    /// `<source>/.clank/worktrees/<name>`.
    #[arg(long, value_name = "DIR")]
    pub path: Option<PathBuf>,
    /// Full local CLONE at `.clank/clones/<name>` instead of a
    /// linked worktree: an independent repo whose only remote is
    /// the local main root (removable — that's the point).
    /// Conflicts with `--path` (clones are never relocated; the
    /// descriptor, not the path, is the identity) and `--pr` (a
    /// fetched PR head is reachable from no main-root ref, and git
    /// does not guarantee unreachable objects survive a clone).
    #[arg(long, conflicts_with_all = ["path", "pr"])]
    pub clone: bool,
    /// Seed the fork's roster from this user-scope team template
    /// (`~/.clank/config.json#/teams`) instead of copying the source
    /// repo's roster. Members with a bound session in the source get
    /// their sessions forked; the rest start fresh.
    #[arg(long, value_name = "NAME")]
    pub team: Option<String>,
    /// Move a draft from the source repo's `.clank/drafts/` into the
    /// fork's queue. Repeatable — the first named draft gets the lowest
    /// priority (000, then 001, …), so the forked master is handed them
    /// in the order given. `.md` suffix optional.
    #[arg(short = 'd', long = "draft", value_name = "NAME")]
    pub drafts: Vec<String>,
    /// Extra orienting context for the forked sessions (appended
    /// to the standard orientation prompt).
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,
    /// Skip the default tab-opening when run inside zellij.
    /// Outside zellij fork never auto-spawns a session.
    #[arg(long)]
    pub no_open: bool,
}

#[derive(Args, Debug)]
pub struct RereviewArgs {
    /// Plan to re-open. Defaults to the active plan.
    pub plan: Option<String>,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct RewireArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Read git `post-rewrite` pairs (`<old> <new> [extra]`,
    /// one per line) from stdin and rewire feedback in place. Required:
    /// stdin is the only input, and it stays a flag because the
    /// `post-rewrite` hook `clank init` installs passes it.
    #[arg(long, required = true)]
    pub from_stdin: bool,
}

#[derive(Args, Debug)]
pub struct LogArgs {
    /// Commit range (git-log style). `<sha>` = from sha to HEAD.
    /// `<from>..<to>` = exclusive from, inclusive to. Omit for
    /// the last `-n` commits from HEAD.
    pub range: Option<String>,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    #[arg(short = 'j', long)]
    pub json: bool,
    #[arg(long, value_name = "PLAN")]
    pub plan: Option<String>,
    /// Number of commits to fold from HEAD (default 30).
    #[arg(short = 'n', default_value_t = 30)]
    pub limit: usize,
    /// Compact one-line-per-commit output.
    #[arg(long)]
    pub oneline: bool,
    /// Leave github events out of the timeline
    /// (log-timeline-github-events).
    #[arg(long)]
    pub no_github: bool,
    /// Show history reconstruction diagnostics instead of the timeline.
    /// Respects the commit range, -n and --plan; --json emits typed records.
    #[arg(long)]
    pub diagnostics: bool,
}

#[derive(Args, Debug)]
pub struct HtmlArgs {
    #[command(subcommand)]
    pub command: Option<HtmlCmd>,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH", global = true)]
    pub repo: Option<PathBuf>,
    /// Ignore the cached `clank:last-built-sha` marker and
    /// re-render every page from scratch.
    #[arg(long)]
    pub rebuild: bool,
    /// Suppress the progress bar (also auto-suppressed when
    /// stderr isn't a TTY).
    #[arg(long)]
    pub quiet: bool,
}

#[derive(clap::Subcommand, Debug)]
pub enum HtmlCmd {
    /// Build the site and open it in your browser
    ///
    /// Opens the index, or one plan's page when a plan is named.
    Open(HtmlOpenArgs),
}

#[derive(clap::Args, Debug)]
pub struct HtmlOpenArgs {
    /// Plan name. When supplied, the browser opens
    /// `plan/<stem>.html` instead of `index.html`. Resolved
    /// against active plans first, then finished — same shape
    /// as `clank diff <plan>`.
    pub plan: Option<String>,
    /// Commit sha (short or full). When supplied, the browser
    /// opens `commit/<full_sha>.html`. Mutually exclusive with a
    /// plan name.
    #[arg(long, conflicts_with = "plan", value_name = "SHA")]
    pub commit: Option<String>,
    /// Queued plan name. When supplied, the browser opens
    /// `queue/<name>.html`. Mutually exclusive with a plan name
    /// or commit.
    #[arg(
        long,
        conflicts_with = "plan",
        conflicts_with = "commit",
        value_name = "NAME"
    )]
    pub queue: Option<String>,
    /// Stashed plan name. When supplied, the browser opens
    /// `stash/<name>.html`. Mutually exclusive with the other targets.
    #[arg(
        long,
        conflicts_with = "plan",
        conflicts_with = "commit",
        conflicts_with = "queue",
        value_name = "NAME"
    )]
    pub stash: Option<String>,
    /// Print the resolved target path on stdout and exit
    /// without launching a browser. Mirrors `--print` on
    /// `clank agent start`, `clank diff`, `clank open`.
    #[arg(long)]
    pub print: bool,
}

#[derive(Args, Debug, Default, Clone, PartialEq, Eq)]
pub struct OpenArgs {
    /// Repo root override. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Open an EXISTING fork (linked worktree under
    /// `.clank/worktrees/<name>`) as a tab, idempotently — no-op if
    /// its tab is already open. Errors if the fork doesn't exist
    /// (`clank fork create <name>` creates it).
    #[arg(long, value_name = "NAME", conflicts_with_all = ["pr", "all"])]
    pub fork: Option<String>,
    /// Open the existing `pr-<N>` fork's tab (same as `--fork pr-<N>`).
    #[arg(long, value_name = "N", conflicts_with_all = ["fork", "all"])]
    pub pr: Option<u32>,
    /// Open a tab for every fork under `.clank/worktrees/` that isn't
    /// already open. Heavy: each fork spawns its full team — use
    /// deliberately.
    #[arg(long, conflicts_with_all = ["fork", "pr"])]
    pub all: bool,
    /// Emit the composed KDL on stdout + the would-be-spawned
    /// argv on stderr, exit 0, don't shell out to zellij. Mirrors
    /// `clank diff --print` / `clank agent start --print`.
    #[arg(long)]
    pub print: bool,
}

/// `clank diff <plan|range>` — launch the configured editor on
/// a plan or commit range diff.
#[derive(Args, Debug)]
pub struct DiffArgs {
    /// Plan name OR git commit range. Auto-resolves: try plan-resolve
    /// first, then range. Use `--plan` / `--range` for an explicit
    /// override when the heuristic guesses wrong.
    pub target: Option<String>,
    /// Explicit plan name (mutually exclusive with `--range` and
    /// the positional target).
    #[arg(long, conflicts_with_all = ["range", "target"])]
    pub plan: Option<String>,
    /// Explicit git commit range (mutually exclusive with `--plan`
    /// and the positional target).
    #[arg(long, conflicts_with_all = ["plan", "target"])]
    pub range: Option<String>,
    /// Agent-supplied hint about what's interesting in this diff.
    /// Surfaced to the editor via `CLANK_DIFF_PROMPT` and the
    /// `{prompt}` template variable.
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,
    /// File region of interest. Format: `path/to/file:start-end`,
    /// `path/to/file:line` (shorthand for `line-line`), or
    /// `path/to/file` (whole file). Repeatable. Surfaced via
    /// `CLANK_DIFF_FOCUS` (newline-separated).
    #[arg(long, value_name = "FILE[:LINES]")]
    pub focus: Vec<String>,
    /// Wait for the editor to exit before returning. Overrides
    /// `diff.wait` from config.
    #[arg(long, conflicts_with = "no_wait")]
    pub wait: bool,
    /// Fire-and-forget. Overrides `diff.wait: true` from config.
    #[arg(long = "no-wait", conflicts_with = "wait")]
    pub no_wait: bool,
    /// Print the composed launch line (program + shell-quoted args
    /// on stdout, env additions on stderr) and exit 0 without
    /// spawning. Mirrors `clank agent start --print`.
    #[arg(long)]
    pub print: bool,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct StatusArgs {
    /// Repo root. Defaults to the cwd's git toplevel. With `--watch -j`
    /// it may be given more than once, to watch every repo named in one
    /// process.
    #[arg(long, value_name = "PATH")]
    pub repo: Vec<PathBuf>,
    /// Emit JSON instead of the human rendering.
    #[arg(short = 'j', long)]
    pub json: bool,
    /// Skip the on-disk state cache: don't read it, don't write it.
    /// Useful for real-world A/B timing against a warm cache and as
    /// a debug escape hatch.
    #[arg(long)]
    pub no_cache: bool,
    /// Specific plan to render. Accepts `<stem>`, `<stem>.md`, or
    /// `<basename>/<stem>.md` — same parser as `clank finish`.
    #[arg(long, value_name = "PLAN")]
    pub plan: Option<String>,
    /// Watch for changes and re-print status when it changes.
    /// Never exits on its own. With `-j`, emits one compact JSON
    /// line per update.
    ///
    /// Watching several repos (`--repo` more than once, or
    /// `--repos-from`), each line is one repo's snapshot with a `repo`
    /// field, the repo's absolute path with symlinks resolved, written
    /// only when that repo's snapshot changes. A repo that cannot be
    /// watched gets one line `{"repo": …, "error": …}` and is tried
    /// again when its path changes or it is added again; the others
    /// carry on.
    #[arg(long)]
    pub watch: bool,
    /// Watch the repos listed in PATH, one per line, as well as any
    /// `--repo`. `-` reads them from stdin and keeps reading: a line
    /// `+PATH` adds a repo, `-PATH` removes one, and a bare `PATH` adds
    /// it. At the end of stdin the set stays as it is.
    #[arg(long, value_name = "PATH|-", requires_all = ["watch", "json"])]
    pub repos_from: Option<PathBuf>,
    /// The repo set a replaced build of this watch handed over.
    #[arg(
        long,
        hide = true,
        requires_all = ["watch", "json"],
        conflicts_with_all = ["repo", "repos_from"]
    )]
    pub handoff: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct WaitCommandArgs {
    #[command(flatten)]
    pub wait: WaitArgs,
}

#[derive(Args, Debug)]
pub struct WaitArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Agent label this caller is waiting as. Keys feedback files
    /// and the participant set. Optional: defaults via the shared
    /// identity resolver: the binding of the session named by
    /// the harness's session variable (see `clank as --help`), or CLANK_AGENT
    /// outside any session. Pass explicitly to override.
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
    /// Exit when the process that spawned this wait goes away.
    ///
    /// The spawner must hand this process a pipe as stdin and hold
    /// the write end; EOF then means the owner is gone, which the
    /// kernel reports on an orderly exit and a SIGKILL alike. Opt-in
    /// on purpose: without it stdin is ignored, so an interactive wait
    /// whose stdin is `/dev/null` does not exit the moment it starts.
    #[arg(long)]
    pub die_with_owner: bool,
    /// The hook's actual session, passed to its owned child.
    #[arg(long, hide = true, requires = "die_with_owner")]
    pub deliver_to_session: Option<String>,
    /// Carry the hook's report, read from the first line of stdin, to the
    /// monitor; print each verdict as a JSON line; and forward the one
    /// delivery result the hook writes on stdin after it.
    #[arg(long, hide = true, requires = "die_with_owner")]
    pub turn_end: bool,
    /// Accepted and ignored: agy and Grok conversations already hold
    /// requests to run `clank wait --automatic`, and a bare wait in their
    /// sessions is now the automatic one. Remove after one release.
    #[arg(long, hide = true)]
    pub automatic: bool,
    /// Emit JSON instead of the human rendering.
    #[arg(short = 'j', long)]
    pub json: bool,
    /// Extra wake source for THIS wait, as the agent-config item JSON
    /// (`{"kind":"github",…}` / `{"kind":"command",…}`) — exactly the
    /// `wait_events` config shape, merged after the config's entries.
    /// Repeatable.
    #[arg(long = "event", value_name = "JSON")]
    pub events: Vec<String>,
    /// OBSERVE the repo instead of waiting for own work: block until
    /// the given event lands, counting only events AFTER the wait
    /// starts. For watching a foreign repo (pair with --repo) — no
    /// session binding is needed there, so --author is ignored.
    /// Fires no lifecycle hooks.
    #[arg(
        long = "for",
        value_enum,
        value_name = "EVENT",
        conflicts_with = "peek"
    )]
    pub r#for: Option<WaitFor>,
    /// One-shot, non-blocking probe: report whether the caller has
    /// actionable work RIGHT NOW and return immediately — never enter the
    /// watcher loop. Unlike a real wait it is SIDE-EFFECT-FREE: it fires no
    /// lifecycle or idle hooks and promotes nothing. Prints the same items
    /// as a real wait; exits 3 with a no-work diagnostic when idle. Used by
    /// SessionStart to check for pending work without blocking.
    #[arg(long)]
    pub peek: bool,
    /// Skip the on-disk state cache.
    #[arg(long)]
    pub no_cache: bool,
}

/// Observer events for `clank wait --for`
/// (wait-for-observer-mode). Delta-from-startup: each fires only
/// for occurrences after the wait began.
#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum WaitFor {
    /// HEAD moved (any new commit).
    Commit,
    /// A plan was finalized.
    Finished,
    /// The repo came to a stop-point: a plan finalized OR a new
    /// unanswered block appeared (someone needs the human).
    Stopped,
}

/// `clank monitor`: one watcher per repo.
#[derive(Args, Debug)]
pub struct MonitorArgs {
    #[command(subcommand)]
    pub command: MonitorCmd,
}

/// `clank remote`: this repo's remote, through the `clank tui` that
/// owns it.
#[derive(clap::Args, Debug)]
pub struct RemoteArgs {
    #[command(subcommand)]
    pub command: RemoteCmd,
    #[arg(long, global = true)]
    pub repo: Option<PathBuf>,
    /// Seconds to wait for the owning TUI's answer.
    #[arg(long, global = true, default_value_t = 30)]
    pub timeout: u64,
}

#[derive(clap::Subcommand, Debug)]
pub enum RemoteCmd {
    /// Who owns this repo's remote, and its state and address.
    Status,
    /// Start serving; already on is done at once.
    On,
    /// Stop serving; already off is done at once.
    Off,
    /// Print a one-time login link; whoever reads it can log in.
    ///
    /// The link alone, on stdout, while the remote is on. An existing
    /// host has none: its own browser URL is printed, whose login is
    /// its own.
    Link,
}

#[derive(clap::Subcommand, Debug)]
pub enum MonitorCmd {
    /// Watch this repo once, for every waiter.
    Start(MonitorStartArgs),
    /// Replace monitors from older builds with this one
    ///
    /// Asks every reachable monitor older than this build to stand down,
    /// and starts this build's in their repos. Run once after installing.
    #[command(hide = true)]
    Upgrade,
}

#[derive(Args, Debug)]
pub struct MonitorStartArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// The path clank is installed at, as the spawning client knows it.
    /// Defaults to this process's own invocation.
    #[arg(long, value_name = "PATH", hide = true)]
    pub installed_at: Option<PathBuf>,
    /// Where `--installed-at` came from: override, invocation or fallback.
    #[arg(long, value_name = "SOURCE", hide = true, requires = "installed_at")]
    pub installed_from: Option<String>,
}

/// `clank nudge`, addressed exactly like `clank send` so the escape
/// hatch is a one-word edit from the command that failed.
#[derive(Args, Debug)]
#[command(group(clap::ArgGroup::new("nudge_recipient").required(true).args(["to", "master"])))]
#[command(group(clap::ArgGroup::new("nudge_body").required(true).args(["message", "file"])))]
pub struct NudgeArgs {
    /// The recipient's repo. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// The agent to nudge, by its label on that repo's roster.
    #[arg(long, value_name = "AGENT")]
    pub to: Option<String>,
    /// Nudge whoever that repo's roster names master.
    #[arg(long)]
    pub master: bool,
    /// The message. Repeat for paragraphs, as with `git commit -m`;
    /// `-m -` reads one paragraph from stdin.
    #[arg(short = 'm', long = "message", value_name = "TEXT")]
    pub message: Vec<String>,
    /// Read the message from a file; `-` reads stdin.
    #[arg(short = 'F', long = "file", value_name = "PATH")]
    pub file: Option<PathBuf>,
}

#[derive(Args, Debug)]
#[command(group(clap::ArgGroup::new("recipient").required(true).args(["to", "master"])))]
#[command(group(clap::ArgGroup::new("body").required(true).args(["message", "file"])))]
pub struct SendArgs {
    /// Require a reply to this concrete agent in the invoking repo.
    #[arg(long, value_name = "AGENT")]
    pub reply_to: Option<String>,
    /// Reply destination repo; defaults to the invoking repo, independently of --repo.
    #[arg(long, value_name = "PATH", requires = "reply_to")]
    pub reply_repo: Option<PathBuf>,
    /// Request best-effort interruption; the event remains pending if unavailable.
    #[arg(long)]
    pub interrupt: bool,
    /// The recipient's repo. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// The agent to send to, by its label on that repo's roster.
    #[arg(long, value_name = "AGENT")]
    pub to: Option<String>,
    /// Send to whoever that repo's roster names master.
    #[arg(long)]
    pub master: bool,
    /// The message. Repeat for paragraphs, as with `git commit -m`;
    /// `-m -` reads one paragraph from stdin.
    #[arg(short = 'm', long = "message", value_name = "TEXT")]
    pub message: Vec<String>,
    /// Read the message from a file; `-` reads stdin.
    #[arg(short = 'F', long = "file", value_name = "PATH")]
    pub file: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct EventsArgs {
    #[command(subcommand)]
    pub command: EventsCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum EventsCmd {
    /// List event metadata without reading content (unhandled by default).
    List(EventsListArgs),
    /// Mark events handled so they stop waking you.
    Ack(EventsAckArgs),
    /// Reply to an event without acknowledging it
    ///
    /// Only for events whose backend takes replies.
    Reply(EventsReplyArgs),
    /// Inspect one event's metadata without reading content.
    Show(EventsShowArgs),
    /// Read an event's content and record delivery to your bound agent.
    Read(EventsShowArgs),
    /// Manage standing watches (default target: whoever is master).
    Watch(EventsWatchArgs),
}

#[derive(Args, Debug)]
pub struct EventsWatchArgs {
    #[command(subcommand)]
    pub command: EventsWatchCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum EventsWatchCmd {
    /// Show the target's watches, numbered from 1.
    List(EventsWatchListArgs),
    /// Add one wake source, in the JSON shape of `clank wait`'s `--event`
    ///
    /// Refused, with nothing written, when an arm would refuse it.
    Add(EventsWatchAddArgs),
    /// Remove the wake source `watch list` numbers N.
    Remove(EventsWatchRemoveArgs),
    /// Change a watch's target while retaining its state.
    Transfer(EventsWatchTransferArgs),
}

#[derive(Args, Debug)]
pub struct EventsWatchTarget {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Pin to this named agent. Omit to target the master role.
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
}

#[derive(Args, Debug)]
pub struct EventsWatchListArgs {
    #[command(flatten)]
    pub target: EventsWatchTarget,
    /// Print JSON entries with n, target, recipient and source.
    #[arg(short = 'j', long)]
    pub json: bool,
    /// Show every target, including agents no longer on the roster.
    #[arg(long, conflicts_with = "author")]
    pub all: bool,
}

#[derive(Args, Debug)]
pub struct EventsWatchTransferArgs {
    #[command(flatten)]
    pub target: EventsWatchTarget,
    /// Source agent (including a removed agent); omit for the master scope.
    #[arg(long, value_name = "AGENT")]
    pub from_author: Option<String>,
    /// Entry number from watch list in the source scope.
    #[arg(value_name = "N")]
    pub n: usize,
}

#[derive(Args, Debug)]
pub struct EventsWatchAddArgs {
    #[command(flatten)]
    pub target: EventsWatchTarget,
    #[arg(value_name = "JSON")]
    pub source: String,
}

#[derive(Args, Debug)]
pub struct EventsWatchRemoveArgs {
    #[command(flatten)]
    pub target: EventsWatchTarget,
    #[arg(value_name = "N")]
    pub n: usize,
}

#[derive(Args, Debug)]
pub struct EventsListArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Agent whose inbox to read (default: the session's binding).
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
    /// Include handled (acked) events too.
    #[arg(long)]
    pub all: bool,
    #[arg(short = 'j', long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct EventsAckArgs {
    /// Answer one logical event. Its backend must accept the answer before ack.
    #[arg(long, value_name = "TEXT")]
    pub reply: Option<String>,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Agent whose inbox to ack in (default: the session's binding).
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
    /// Event ids from `clank events list` — a bare seq, or
    /// `<source>@<seq>` when several sources share a seq.
    #[arg(required = true, value_name = "ID")]
    pub ids: Vec<String>,
}

#[derive(Args, Debug)]
#[command(group(clap::ArgGroup::new("body").required(true).args(["message", "file"])))]
pub struct EventsReplyArgs {
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
    /// Retry this retained operation; omit to send a new deliberate reply.
    #[arg(long, value_name = "OP")]
    pub operation: Option<String>,
    #[arg(value_name = "ID")]
    pub id: String,
    #[arg(short = 'm', long = "message", value_name = "TEXT")]
    pub message: Vec<String>,
    /// Read reply text from PATH; - reads stdin.
    #[arg(short = 'F', long = "file", value_name = "PATH")]
    pub file: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct EventsShowArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Agent whose inbox to read (default: the session's binding).
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
    /// An id from `clank events list`.
    #[arg(value_name = "ID")]
    pub id: String,
    #[arg(short = 'j', long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct FeedbackArgs {
    #[command(subcommand)]
    pub command: FeedbackCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum FeedbackCmd {
    /// Write a feedback file.
    Write(FeedbackWriteArgs),
    /// Show all feedback for a commit.
    Read(FeedbackReadArgs),
}

#[derive(Args, Debug)]
pub struct FeedbackReadArgs {
    /// Commit SHA (default: HEAD).
    #[arg(long, value_name = "SHA", conflicts_with = "plan")]
    pub commit: Option<String>,
    /// Read a whole plan's review cycle: every commit of the plan,
    /// oldest first. Bare `--plan` reads the active plan.
    #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "")]
    pub plan: Option<String>,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    #[arg(short = 'j', long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct FeedbackWriteArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Commit ref (7+ lowercase hex chars). Resolved against
    /// known commits; ambiguous prefixes are an error.
    #[arg(long, value_name = "SHA")]
    pub commit: String,
    /// Verdict. Prepended to the body as `CONTINUE <body>` or
    /// `REQUEST_CHANGES <body>`.
    #[arg(long, value_enum)]
    pub verdict: VerdictArg,
    /// Agent the verdict is attributed to. Defaults to the agent the
    /// calling session is bound to (`clank as`), or, outside any
    /// session, to the `CLANK_AGENT` override; otherwise it is refused,
    /// never guessed. Naming an agent other than the session's binding
    /// is refused as a mistake.
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
    /// Review message (like `git commit -m`). First line is the
    /// summary; subsequent lines are details. Required. Don't restate
    /// the verdict — a leading `CONTINUE:` / `REQUEST_CHANGES:` etc.
    /// matching --verdict is stripped. `-m -` reads it from stdin.
    #[arg(short = 'm', value_name = "MSG")]
    pub message: String,
}

/// Verdict the writer is claiming for this feedback. Maps to
/// [`clank_core::Verdict`] for validation. `Unmarked` is
/// intentionally not selectable — every written file carries a
/// real verdict.
#[derive(Copy, Clone, Debug, clap::ValueEnum)]
pub enum VerdictArg {
    Continue,
    Finished,
    RequestChanges,
}

impl From<VerdictArg> for clank_core::Verdict {
    fn from(v: VerdictArg) -> Self {
        match v {
            VerdictArg::Continue => clank_core::Verdict::Continue,
            VerdictArg::Finished => clank_core::Verdict::Finished,
            VerdictArg::RequestChanges => clank_core::Verdict::RequestChanges,
        }
    }
}

#[derive(Args, Debug)]
pub struct AsArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// The agent label to bind this session to. Subsequent calls
    /// to `clank wait` / `clank auto` / the stop-hook resolve to
    /// this label for the duration of this agent session.
    #[arg(value_name = "AGENT")]
    pub label: String,
}

#[derive(Args, Debug)]
pub struct CloseArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Then delete the repo, once nothing of it is left running. A fork
    /// `clank fork create` recorded making is removed as `clank fork
    /// remove` would; any other repo needs `--yes`.
    #[arg(long)]
    pub rm: bool,
    /// Confirm `--rm` deleting a repo clank has no record of creating,
    /// and whatever uncommitted work or unpushed clone commits it holds.
    #[arg(long, requires = "rm")]
    pub yes: bool,
}

#[derive(Args, Debug)]
pub struct AutoArgs {
    #[command(subcommand)]
    pub command: AutoCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum AutoCmd {
    /// Let the Stop hook hand this session its work
    On(AutoOnArgs),
    /// Drive this session by hand
    Off(AutoOffArgs),
    /// Print this session's auto-mode and its roster role
    Status(AutoStatusArgs),
}

#[derive(Args, Debug)]
pub struct AutoOnArgs {
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct AutoOffArgs {
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct AutoStatusArgs {
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Emit JSON instead of the human rendering.
    #[arg(short = 'j', long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct DoctorArgs {
    /// Repo root override. Defaults to the cwd's git toplevel
    /// (which falls back to "no repo" if cwd isn't in a git
    /// checkout — repo checks are skipped in that case).
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Emit JSON instead of the human rendering.
    #[arg(short = 'j', long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct SetupArgs {
    /// Install Grok assets for this repo's configured Grok agent/profile.
    #[arg(long, value_name = "AGENT")]
    pub grok_agent: Option<String>,
    /// Repo used by --grok-agent. Defaults to the current repo.
    #[arg(long, value_name = "PATH", requires = "grok_agent")]
    pub repo: Option<PathBuf>,
    /// Overwrite skill/command files even if they've drifted
    /// from the embedded content (e.g. user manually edited).
    /// Hook entries in settings.json / hooks.json are always
    /// merged regardless of this flag.
    #[arg(long)]
    pub force: bool,
    /// Show what would change without writing anything.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct QuestionHookArgs {
    /// Carry one question observation, read from stdin, to the monitor
    /// on the hook's behalf.
    #[arg(long, hide = true)]
    pub deliver: bool,
}

#[derive(Args, Debug)]
pub struct StopHookArgs {
    /// Which agent CLI is invoking this hook. Set by
    /// `clank setup` in the hook config; agents don't pass it
    /// themselves. Used to render the per-tool continuation
    /// wire shape (claude: exit 2 + stderr; codex: exit 0 +
    /// stdout JSON).
    #[arg(long, value_enum)]
    pub tool: ToolArg,
    /// Repo root override. Defaults to the cwd reported in the
    /// hook stdin JSON (which IS the agent's cwd at stop time).
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// SessionStart handler: binds the session clank launched (and
    /// rebinds after `/clear`) and surfaces pending work as
    /// additionalContext. Installed for claude in either loop mode and
    /// for codex; never fails a session start.
    #[arg(long)]
    pub session_start: bool,
    /// Claude's PostCompact handler: a compaction can end the parked
    /// Stop wait, so this arms it again. Installed as an `asyncRewake` entry
    /// beside the asyncrewake Stop entry.
    #[arg(long, conflicts_with = "session_start")]
    pub post_compact: bool,
    /// Claude's SubagentStop and SubagentStart handler: reports that a
    /// subagent of the session stopped or started, so work the agent
    /// declared stays attended while that subagent waits on work of its
    /// own. Returns at once and never wakes anything itself.
    #[arg(long, value_enum, conflicts_with_all = ["session_start", "post_compact"])]
    pub subagent: Option<SubagentArg>,
    /// Resume the parked hook this process replaced, from the handoff it
    /// left here. Passed only by clank itself, when a newer build is
    /// installed under a parked hook.
    #[arg(long, value_name = "PATH", hide = true)]
    pub handoff: Option<PathBuf>,
    /// Delivery-loop mode, written into the installed entry by
    /// `clank setup` (claude-asyncrewake-work-loop). The hook obeys
    /// ITS OWN argv — never a runtime capability probe — so the
    /// static hook entry and the behavior cannot drift.
    #[arg(long = "loop", value_enum)]
    pub loop_mode: Option<LoopModeArg>,
    /// Report a turn the harness saw start or end, for a harness that has
    /// no readable record of its own (OpenCode's plugin). Prints whether
    /// clank will retry through a recovery helper or only tell a person.
    #[arg(long, value_enum)]
    pub observe: Option<ObserveArg>,
    /// The harness's id for the observed turn.
    #[arg(long, requires = "observe")]
    pub turn_id: Option<String>,
    /// The harness's name for a failure's error, with `--observe failed`.
    #[arg(long, requires = "observe")]
    pub class: Option<String>,
    /// The failure's HTTP status, when the harness reports one.
    #[arg(long, requires = "observe")]
    pub status: Option<u16>,
    /// Park as this session's recovery helper: wait for the monitor to
    /// authorize one retry, then print it. Never takes inbox work.
    #[arg(long, conflicts_with_all = ["observe", "recovery_reply", "session_start"])]
    pub recovery_helper: bool,
    /// Answer a recovery attempt this helper was handed.
    #[arg(long, value_enum, requires = "attempt")]
    pub recovery_reply: Option<RecoveryReplyArg>,
    #[arg(long, requires = "opened_by")]
    pub attempt: Option<u32>,
    /// The failed turn whose episode the attempt belongs to, as the
    /// monitor handed it.
    #[arg(long, requires = "attempt")]
    pub opened_by: Option<String>,
    /// The turn the attempt started, when the harness named it.
    #[arg(long, requires = "recovery_reply")]
    pub started: Option<String>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum SubagentArg {
    Start,
    Stop,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ObserveArg {
    Started,
    Completed,
    Failed,
    Interrupted,
    Retry,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum RecoveryReplyArg {
    Submitted,
    Refused,
    Indeterminate,
}

/// `--loop` value for the claude stop hook.
#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum LoopModeArg {
    /// Park the shared long-poll inside an asyncRewake hook; work
    /// wakes the session via exit 2 + stderr.
    Asyncrewake,
}

/// `--tool` value. Mirrors [`clank_core::Tool`].
#[derive(Copy, Clone, Debug, clap::ValueEnum)]
pub enum ToolArg {
    Claude,
    Codex,
    Grok,
    /// One word, like the binary (clap would kebab-case the variant).
    #[value(name = "opencode")]
    OpenCode,
    Agy,
}

impl From<ToolArg> for clank_core::Tool {
    fn from(t: ToolArg) -> Self {
        match t {
            ToolArg::Claude => clank_core::Tool::Claude,
            ToolArg::Codex => clank_core::Tool::Codex,
            ToolArg::Grok => clank_core::Tool::Grok,
            ToolArg::OpenCode => clank_core::Tool::OpenCode,
            ToolArg::Agy => clank_core::Tool::Agy,
        }
    }
}

#[derive(Args, Debug)]
pub struct QueueArgs {
    #[command(subcommand)]
    pub command: Option<QueueCmd>,
    #[arg(long, value_name = "PATH", global = true)]
    pub repo: Option<PathBuf>,
}

/// Read-only inspection of the repo's registered agents.
#[derive(Args, Debug)]
pub struct AgentArgs {
    #[command(subcommand)]
    pub command: AgentCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum AgentCmd {
    /// List the roster: each agent's role, review tier and binding
    List(AgentListArgs),
    /// Start an agent's tool, resuming its session when it has one
    ///
    /// The tool runs with the agent's launch profile. A session bound
    /// with the same tool is resumed. Without one, or when the roster
    /// now names a different tool, the tool starts fresh and binds as it
    /// starts; the old binding stays until the new session reports in.
    /// An OpenCode session is created through OpenCode and bound by clank
    /// before launch instead, replacing the old binding then, as is a bound
    /// one OpenCode's store no longer has.
    ///
    /// Before launching, the start repairs what it can, saying each repair
    /// in one line: a directory that is in no git repository gets one,
    /// clank's hooks are installed in the store the tool will use, and
    /// the tool's trust is recorded for the repo. What it cannot repair
    /// refuses the start. The tool gets HOME and its store absolute; a
    /// default store is the store variable removed, never set empty.
    ///
    /// A Claude start then awaits its session's check-in for 60 seconds.
    /// An exec that fails is recorded with its error at once; past the
    /// window, `clank status` says why it did not start, from what it left
    /// that ties to it: its session kept in another store, a session that
    /// never checked in, a process that exited, a pane that never launched
    /// it, or a cause that is unknown, naming any session that merely
    /// changed meanwhile as a candidate. An agent attending the repo is
    /// told once.
    Start(AgentStartArgs),
    /// Put an agent on this repo's roster, with its review tier
    ///
    /// By name, the agent is copied from your library (`clank team agent
    /// add` puts one there); with `--tool`, it is defined here. `--review`
    /// sets the tier; without it the agent becomes master on a roster that
    /// has none, and a `commit` reviewer otherwise. In a repo with no
    /// `.clank/config.json` it first sets up what `clank init` would
    /// (`.clank/.gitignore`, the `post-rewrite` hook) but imports no team.
    #[command(after_long_help = "\
Examples:
  # a codex reviewer that reviews every commit
  clank agent add codex --tool codex --review commit
  # the tool's own arguments go after --
  clank agent add web --tool codex -- --no-daemon -c model=o3
  # copy an agent from your library by name
  clank agent add opus")]
    Add(AgentAddArgs),
    /// Add a copy of an agent that continues in a fork of its session
    ///
    /// The copy gets the source's tool, launch profile and auto-mode
    /// setting, and the tier from `--review` (`standby` when omitted; a
    /// clone is never the master, `agent make-master` does that). Its
    /// first start forks the source's session, with a prompt telling it
    /// who it now is; `--fresh` starts it in a new session instead, as
    /// does a session that cannot be forked. Like `agent add`, it only
    /// changes the roster: the status TUI opens the new agent's pane.
    #[command(after_long_help = "\
Examples:
  # a standby that shares the master's context
  clank agent clone alice alice-2
  # a commit reviewer with the same launch profile, starting fresh
  clank agent clone bob bob-2 --review commit --fresh")]
    Clone(AgentCloneArgs),
    /// Bind a named session to an agent
    ///
    /// For reattaching a session found in a tool's store, on another
    /// agent's behalf. Unlike `clank as` it reads no session from the
    /// environment and touches no pane. The tool is the agent's roster
    /// tool unless `--tool` names another, and the session must be in that
    /// tool's store, under the agent's launch profile HOME when it sets
    /// one, before the binding changes; a refusal leaves the old binding.
    /// OpenCode's store cannot be read, so its sessions need `--force`.
    #[command(after_long_help = "\
Examples:
  # reattach a codex thread found in ~/.codex/sessions
  clank agent bind codex --session 019b1f3e-7c2a-7d10-9e44-5b8f2a6c1d90 --repo ../team")]
    Bind(AgentBindArgs),
    /// Make an agent the repo's master
    ///
    /// The previous master becomes a `commit` reviewer. The agent must
    /// already be on the roster.
    #[command(name = "make-master")]
    Promote(AgentPromoteArgs),
    /// Take an agent off this repo's roster
    ///
    /// Its feedback history is kept. Your library's copy, if any, is not
    /// touched (`clank team agent remove` does that).
    Remove(AgentRemoveArgs),
    /// Change what a reviewer reviews
    ///
    /// The tiers are `commit`, `plan`, `final`, `gate`, and `standby`
    /// (reviews nothing). The agent's session and pane are untouched.
    /// The master has no tier; this refuses it.
    SetReview(AgentSetReviewArgs),
    /// Replace one reviewer with another in the same role
    ///
    /// One config write, so the role is never vacant and the gate never
    /// briefly expects fewer reviewers. The incoming agent is copied
    /// from your library and must not already be on the roster. The
    /// master is not swapped this way (use `agent make-master`).
    Swap(AgentSwapArgs),
    /// Show or set how an agent's tool is launched
    ///
    /// Bare, it shows the launch profile and the command `agent start`
    /// would run. Given `--cmd`, `--env` or `-- <args>`, that is the
    /// agent's whole new launch (nothing is kept from before); `--clear`
    /// is the bare tool. The agent keeps its role, session and pane, and
    /// the change applies from its next start.
    Config(AgentConfigArgs),
}

#[derive(Args, Debug)]
pub struct AgentSwapArgs {
    /// Reviewer to swap OUT. Must be on the roster.
    pub out: String,
    /// Reviewer to swap IN. Must NOT already be on the roster; its
    /// description is copied from the user-scope library.
    #[arg(value_name = "IN")]
    pub into: String,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct AgentListArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Emit machine-readable JSON instead of human text.
    #[arg(short = 'j', long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct AgentStartArgs {
    /// Agent label to start.
    #[arg(value_name = "AGENT")]
    pub name: String,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Instead of execing the composed command, print the argv
    /// (shell-quoted, on stdout) and the env diff (on stderr)
    /// and exit 0. Useful for `clank open` to introspect
    /// the spawn line, and for integration tests that can't
    /// observe an exec'd process.
    #[arg(long)]
    pub print: bool,
}

#[derive(Args, Debug)]
pub struct AgentAddArgs {
    /// Agent label to add.
    #[arg(value_name = "AGENT")]
    pub label: String,
    /// Tool this agent runs, to define it here. Omit it to add `<label>`
    /// by name, copied from your library (`clank team agent add`).
    #[arg(long, value_enum)]
    pub tool: Option<ToolArg>,
    /// Tier for the new roster entry: `commit`, `plan`, `final`,
    /// `gate`, or `standby`. Omitted, the agent becomes master on a roster
    /// that has none, and `commit` otherwise.
    #[arg(long, value_enum)]
    pub review: Option<ReviewKindArg>,
    /// The executable `clank agent start` runs, instead of the tool's
    /// own name.
    #[arg(long, value_name = "EXECUTABLE")]
    pub cmd: Option<String>,
    /// An environment variable for the agent's process, `KEY=VAL`;
    /// repeatable. It wins over the inherited environment. A per-agent
    /// tool home goes here: `--env CODEX_HOME=~/.codex-browser`.
    #[arg(long = "env", value_name = "KEY=VAL")]
    pub env: Vec<String>,
    /// Pin the model the agent's tool starts on, passed in that tool's own
    /// launch flag. Omitted, the tool's own default applies. Refused for a
    /// tool that takes no model at launch, and beside tool arguments that
    /// already choose one.
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// Pin the reasoning effort the agent's tool starts with, in that
    /// tool's own setting; a value the tool lists none of is refused.
    /// Omitted, the tool's own default applies.
    #[arg(long, value_name = "EFFORT")]
    pub effort: Option<String>,
    /// Initial prompt passed to the resumed tool as a trailing
    /// positional. Pass `""` to explicitly disable the prompt
    /// (escape hatch when `auto_mode == On` but you don't want
    /// the default `Session resumed.` prompt). Unset = follow
    /// auto_mode default.
    #[arg(long, value_name = "STRING")]
    pub initial_prompt: Option<String>,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// The tool's own arguments, after `--`, exactly as you would type
    /// them to the tool: `clank agent add web --tool codex -- --no-daemon
    /// -c key=value`. Keep them to the few flags that select a
    /// configuration; MCP servers and feature switches belong in the
    /// tool's own config file or a per-agent home (`--env`).
    #[arg(last = true, value_name = "TOOL ARGS")]
    pub tool_args: Vec<String>,
}

#[derive(Args, Debug)]
pub struct AgentCloneArgs {
    /// Agent to copy. Must be on the roster.
    #[arg(value_name = "FROM")]
    pub from: String,
    /// Label for the copy. Must not be on the roster.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Tier for the copy: `commit`, `plan`, `final`, `gate`, or
    /// `standby`. Omitted, it is `standby`.
    #[arg(long, value_enum)]
    pub review: Option<ReviewKindArg>,
    /// Start the copy in a new session instead of a fork of the source's.
    #[arg(long)]
    pub fresh: bool,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct AgentConfigArgs {
    /// Agent label.
    #[arg(value_name = "AGENT")]
    pub name: String,
    /// The executable `clank agent start` runs, instead of the tool's
    /// own name.
    #[arg(long, value_name = "EXECUTABLE")]
    pub cmd: Option<String>,
    /// An environment variable for the agent's process, `KEY=VAL`;
    /// repeatable.
    #[arg(long = "env", value_name = "KEY=VAL")]
    pub env: Vec<String>,
    /// Pin the model the agent's tool starts on, keeping the rest of its
    /// launch. Refused for a tool that takes no model at launch, and
    /// beside tool arguments that already choose one.
    #[arg(long, value_name = "MODEL", conflicts_with = "clear_model")]
    pub model: Option<String>,
    /// Drop the model pin: the tool's own default applies again.
    #[arg(long)]
    pub clear_model: bool,
    /// Pin the reasoning effort the agent's tool starts with, keeping the
    /// rest of its launch.
    #[arg(long, value_name = "EFFORT", conflicts_with = "clear_effort")]
    pub effort: Option<String>,
    /// Drop the effort pin: the tool's own default applies again.
    #[arg(long)]
    pub clear_effort: bool,
    /// Empty the launch profile, pins included, so the bare tool runs
    /// again.
    #[arg(long, conflicts_with_all = ["cmd", "env", "tool_args", "model", "clear_model", "effort", "clear_effort"])]
    pub clear: bool,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// The tool's own arguments, after `--`, exactly as you would type
    /// them to the tool.
    #[arg(last = true, value_name = "TOOL ARGS")]
    pub tool_args: Vec<String>,
}

#[derive(Args, Debug)]
pub struct AgentBindArgs {
    /// Agent label to bind. Must be on the roster.
    #[arg(value_name = "AGENT")]
    pub label: String,
    /// The session id, as the tool names it.
    #[arg(long, value_name = "ID")]
    pub session: String,
    /// The tool the session belongs to. Defaults to the agent's roster
    /// tool.
    #[arg(long, value_enum)]
    pub tool: Option<ToolArg>,
    /// Bind without checking a store clank cannot read (OpenCode's). A
    /// session a readable store lacks is still refused.
    #[arg(long)]
    pub force: bool,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct AgentPromoteArgs {
    /// Agent label to designate as the repo's master. Must already
    /// be on the roster (`clank agent add <name>` first).
    #[arg(value_name = "AGENT")]
    pub name: String,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct AgentRemoveArgs {
    /// Agent label to remove.
    #[arg(value_name = "AGENT")]
    pub label: String,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct AgentSetReviewArgs {
    /// Reviewer label whose tier to change.
    #[arg(value_name = "AGENT")]
    pub name: String,
    /// New tier: `commit`, `plan`, `final`, `gate`, or `standby`.
    #[arg(value_enum)]
    pub review: ReviewKindArg,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

/// `clank team` — GLOBAL roster-template library only
/// (`~/.clank/config.json#/teams`). A "team" is no longer a repo
/// concept: the repo's roster (`clank agent …`) is the operating
/// team. `save` captures the repo roster as a template; `init
/// --team` seeds a repo from one. Plan: `repo-agents-no-team`.
#[derive(Args, Debug)]
pub struct TeamArgs {
    #[command(subcommand)]
    pub command: TeamCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum TeamCmd {
    /// Save this repo's roster as a team other repos can use
    ///
    /// The roster's agent definitions are copied into your user-scope
    /// library. Refuses if one of them already exists there with a
    /// different body; `--force` overwrites an existing team name.
    Save(TeamSaveArgs),
    /// List the global team-template library (user-scope).
    List(TeamListArgs),
    /// Your library of agent descriptions, which rosters and teams copy
    ///
    /// A description is a tool and its launch, with no role: a repo's
    /// roster gives it one when `clank agent add <name>` copies it.
    Agent(TeamAgentArgs),
    /// Show a single global team template (its roster).
    Show(TeamShowArgs),
    /// Remove a saved team
    ///
    /// Needs `--force`: clank cannot tell which repos were seeded from
    /// it.
    #[command(name = "remove")]
    Delete(TeamDeleteArgs),
}

#[derive(Args, Debug)]
pub struct TeamAgentArgs {
    #[command(subcommand)]
    pub command: TeamAgentCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum TeamAgentCmd {
    /// Save an agent description to your library
    Add(TeamAgentAddArgs),
    /// Remove a description from your library and the teams that use it
    Remove(TeamAgentRemoveArgs),
    /// List your library's agent descriptions
    List(TeamListArgs),
}

#[derive(Args, Debug)]
pub struct TeamAgentAddArgs {
    /// Agent label.
    #[arg(value_name = "AGENT")]
    pub label: String,
    /// Tool this agent runs.
    #[arg(long, value_enum)]
    pub tool: ToolArg,
    /// The executable `clank agent start` runs, instead of the tool's
    /// own name.
    #[arg(long, value_name = "EXECUTABLE")]
    pub cmd: Option<String>,
    /// An environment variable for the agent's process, `KEY=VAL`;
    /// repeatable.
    #[arg(long = "env", value_name = "KEY=VAL")]
    pub env: Vec<String>,
    /// Pin the model the agent's tool starts on, as for `agent add`.
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// Pin the reasoning effort the agent's tool starts with, as for
    /// `agent add`.
    #[arg(long, value_name = "EFFORT")]
    pub effort: Option<String>,
    /// Initial prompt passed to the resumed tool, as for `agent add`.
    #[arg(long, value_name = "STRING")]
    pub initial_prompt: Option<String>,
    /// The tool's own arguments, after `--`, exactly as you would type
    /// them to the tool.
    #[arg(last = true, value_name = "TOOL ARGS")]
    pub tool_args: Vec<String>,
}

#[derive(Args, Debug)]
pub struct TeamAgentRemoveArgs {
    /// Agent label.
    #[arg(value_name = "AGENT")]
    pub label: String,
}

#[derive(Args, Debug)]
pub struct TeamListArgs {
    /// Emit machine-readable JSON instead of human text.
    #[arg(short = 'j', long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct TeamShowArgs {
    /// Team template name to show (user-scope `teams`).
    pub team: String,
    /// Emit machine-readable JSON instead of human text.
    #[arg(short = 'j', long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct TeamDeleteArgs {
    /// Team name to delete.
    pub team: String,
    /// Delete even if a repo may be seeded from this template
    /// (clank can't introspect that, so this is the explicit user
    /// opt-in).
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug)]
pub struct TeamSaveArgs {
    /// Name to publish THIS repo's team under in the global
    /// library (`~/.clank/config.json#/teams`).
    pub name: String,
    /// Overwrite an existing user-scope team of the same name.
    /// Does NOT bypass the agent-body collision check — that's a
    /// hard error regardless.
    #[arg(long)]
    pub force: bool,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
#[clap(rename_all = "snake_case")]
pub enum ReviewKindArg {
    Commit,
    Plan,
    Final,
    Gate,
    /// Reviews nothing; woken for everything else.
    Standby,
}

impl From<ReviewKindArg> for crate::cli::teams_config::ReviewKind {
    fn from(a: ReviewKindArg) -> Self {
        use crate::cli::teams_config::ReviewKind;
        match a {
            ReviewKindArg::Commit => ReviewKind::Commit,
            ReviewKindArg::Plan => ReviewKind::Plan,
            ReviewKindArg::Final => ReviewKind::Final,
            ReviewKindArg::Gate => ReviewKind::Gate,
            ReviewKindArg::Standby => ReviewKind::Standby,
        }
    }
}

#[derive(clap::Subcommand, Debug)]
pub enum QueueCmd {
    /// Queue a drafted plan
    ///
    /// The body comes from `.clank/drafts/<name>.md`, which this consumes,
    /// or from `-m "<body>"` for a trivial inline body. It lands at
    /// `.clank/queue/<NNN>-<name>.md`. Empty or header-only content is
    /// rejected.
    #[command(after_long_help = "\
Examples:
  # after writing .clank/drafts/fix-the-parser.md
  clank queue add fix-the-parser
  clank queue add tidy-readme --priority 200 -m \"# Tidy the README\"")]
    Add(QueueAddArgs),
    /// Remove an item from the queue.
    Remove(QueueRemoveArgs),
    /// Promote a queued item to an active plan.
    Promote(QueuePromoteArgs),
    /// Change a queued item's priority (renames its `NNN-` prefix).
    Reprioritise(QueueReprioritiseArgs),
    /// Move a queued plan back to drafts
    ///
    /// The inverse of `add`: the body returns to
    /// `.clank/drafts/<name>.md`. `remove` deletes it instead.
    Unqueue(QueueUnqueueArgs),
}

#[derive(Args, Debug)]
pub struct QueueUnqueueArgs {
    pub name: String,
}

#[derive(Args, Debug)]
pub struct PickArgs {
    /// Plan stem(s) to copy from `--from`. Replayed in SOURCE order
    /// (their stacking order over there), regardless of argument order.
    #[arg(required = true)]
    pub plans: Vec<String>,
    /// Branch (or any committish) to copy the plans FROM. Never
    /// modified — `pick` is a copy, not a move.
    #[arg(long, value_name = "COMMITTISH")]
    pub from: String,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Collapse each picked plan's commit stack into ONE commit on
    /// this branch (N plans → N commits, in source order). The commit
    /// message reuses the plan's finalize WHY when it has one.
    #[arg(long)]
    pub squash: bool,
    /// Strip the plan's `.clank/` artifacts from what lands — the code
    /// is copied, the plan file / review scaffolding is not. Commits
    /// that become empty after the strip are dropped. Composes with
    /// --squash (one clean commit).
    #[arg(long)]
    pub purge: bool,
    /// Print the resolved plan order and each plan's commits without
    /// picking anything (the same computation the live run applies).
    #[arg(long = "dry-run")]
    pub dry: bool,
}

#[derive(Args, Debug)]
pub struct QueueAddArgs {
    pub name: String,
    #[arg(long, default_value_t = crate::cli::queue::ADD_PRIORITY)]
    pub priority: u16,
    /// Inline body. Multi-line allowed (newlines preserved). `-m -`
    /// reads it from stdin. Omit to take the body from
    /// `.clank/drafts/<name>.md`.
    #[arg(short = 'm', long)]
    pub message: Option<String>,
}

/// `clank loop`: an agent's standing instruction in place of its role.
#[derive(Args, Debug)]
pub struct LoopArgs {
    #[command(subcommand)]
    pub command: LoopCmd,
    #[arg(long, value_name = "PATH", global = true)]
    pub repo: Option<PathBuf>,
}

#[derive(clap::Subcommand, Debug)]
pub enum LoopCmd {
    /// Start an agent's loop
    ///
    /// Writes `.clank/agents/<agent>/LOOP.md`. Say in it when the loop may
    /// be ended. Refuses to replace a running loop without `--replace`.
    Set(LoopSetArgs),
    /// Print an agent's loop instruction, or how its last loop ended
    Show(LoopShowArgs),
    /// End an agent's loop, saying which condition was met
    ///
    /// Removes LOOP.md; the agent's role resumes. The reason is kept for
    /// `clank status` until another loop starts.
    End(LoopEndArgs),
}

#[derive(Args, Debug)]
pub struct LoopSetArgs {
    /// The agent to give the loop. Defaults to the caller's binding.
    #[arg(long, value_name = "AGENT")]
    pub agent: Option<String>,
    /// Take the instruction from `.clank/drafts/<name>.md`, consuming it.
    #[arg(
        value_name = "NAME",
        conflicts_with = "message",
        required_unless_present = "message"
    )]
    pub name: Option<String>,
    /// The instruction inline. `-m -` reads it from stdin.
    #[arg(short = 'm', long)]
    pub message: Option<String>,
    /// Overwrite a running loop.
    #[arg(long)]
    pub replace: bool,
}

#[derive(Args, Debug)]
pub struct LoopShowArgs {
    /// The agent whose loop to show. Defaults to the caller's binding.
    #[arg(long, value_name = "AGENT")]
    pub agent: Option<String>,
}

#[derive(Args, Debug)]
pub struct LoopEndArgs {
    /// The agent whose loop to end. Defaults to the caller's binding.
    #[arg(long, value_name = "AGENT")]
    pub agent: Option<String>,
    /// Which of the loop's end conditions was met. `-m -` reads it from
    /// stdin.
    #[arg(short = 'm', long)]
    pub message: String,
}

#[derive(Args, Debug)]
pub struct QueueRemoveArgs {
    pub name: String,
}

#[derive(Args, Debug)]
pub struct QueuePromoteArgs {
    pub name: String,
}

#[derive(Args, Debug)]
pub struct QueueReprioritiseArgs {
    pub name: String,
    /// New priority, 0-999 (lower = promoted sooner).
    pub priority: u16,
}

#[derive(Args, Debug, Clone)]
pub struct FinishArgs {
    /// Plan to finalize. Accepts `<repo>/<stem>.md` or just `<stem>`.
    /// Optional when the cwd-repo has exactly one in-flight active plan.
    pub plan: Option<String>,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// REQUIRED (when authoring the finish commit): the whole plan's commit
    /// message — a brief WHAT subject and a WHY body, written as if the whole
    /// plan were one commit. It becomes the plan's squash summary. A bare
    /// `finish` / subject-only message is rejected. Repeatable, git-style:
    /// each `-m` becomes a paragraph (e.g. `-m "<subject>" -m "<why>"`),
    /// and `-m -` reads one paragraph from stdin.
    #[arg(short = 'm', long)]
    pub message: Vec<String>,
    /// After finalize, strip the plan's `.clank/` artifacts
    /// from history (runs the rewrite engine on the just-extended
    /// range). The finalize snapshot is included in the strip.
    #[arg(long)]
    pub purge: bool,
    /// After finalize, collapse the plan's commits into one with
    /// the supplied message. Commits in the range that are not the
    /// plan's (adhoc, or another plan's) move ahead of it, each keeping
    /// its own message and author; only one that will not apply there
    /// refuses the squash, and then nothing is rewritten. Combine with
    /// `--purge` to also strip the plan's `.clank/` artifacts.
    #[arg(long, value_name = "MSG")]
    pub squash: Option<String>,
    /// Opt OUT of `finish.autosquash` for this one finish — keep the plan's
    /// individual commits (e.g. a bisectable refactor). No effect when
    /// autosquash is off or `--squash` is given explicitly.
    #[arg(long, conflicts_with = "squash")]
    pub no_squash: bool,
    /// Write the rewritten history to a fresh branch instead of
    /// in-place. Only meaningful with `--purge`/`--squash`.
    #[arg(long, value_name = "NAME")]
    pub into_branch: Option<String>,
    /// Preview any history edit this finish would perform, without creating
    /// commits or moving refs: the `--purge`/`--squash` rewrite plan, or the
    /// reword plan for a bare `-m` on an already-finished plan (the same
    /// computation the live run applies). Ignored on a plain fresh finish
    /// (no history rewrite happens there).
    #[arg(long = "dry-run")]
    pub dry: bool,
    /// Finalize even when the review gate hasn't said FINISHED
    /// (unreviewed / continued / changes-requested / pending gate tier).
    /// Bypasses ONLY the review-gate readiness: messages stay mandatory,
    /// autosquash still applies, and safety refusals (dirty plan file,
    /// missing plan file, open human block, no reviewable commit) stand.
    #[arg(long)]
    pub force: bool,
    /// Skip the on-disk state cache: don't read it, don't write it.
    #[arg(long)]
    pub no_cache: bool,
}

#[derive(Args, Debug)]
/// Bare `clank stash [PLAN]` IS a push, as `git stash` is — the
/// verbs are for the rest (stash-does-what-you-mean).
///
/// The push options live on the parent for the bare form only: with
/// a verb present they are refused by [`crate::cli::stash::run`]
/// rather than parsed and dropped — `clank stash --dry-run drop foo` must
/// not run a drop the operator asked to preview (codex on 70a17f8).
/// Each verb carries its own `--repo`. A verb's name always means the
/// verb, even after an option (`subcommand_precedence_over_arg`); a
/// plan called `list` is stashed with `push list`. clap's own
/// `args_conflicts_with_subcommands` is NOT the tool: with a parent
/// positional it stops recognising the verb once an option was seen,
/// so `--repo /x list` would stash a plan named `list`.
#[command(subcommand_precedence_over_arg = true)]
pub struct StashArgs {
    #[command(subcommand)]
    pub command: Option<StashCmd>,
    #[command(flatten)]
    pub push: StashPushArgs,
}

#[derive(clap::Subcommand, Debug)]
pub enum StashCmd {
    /// Set a plan aside, the same as bare `clank stash`
    ///
    /// Its commits are kept restorable on a protective ref and taken off
    /// the branch.
    Push(StashPushArgs),
    /// Bring a stashed plan back onto the branch
    ///
    /// Replays its commits onto HEAD and consumes the stash. The replayed
    /// commits are reviewed afresh.
    Pop(StashPopArgs),
    /// Print a stashed plan's body (from its protective ref) + commits.
    Show(StashShowArgs),
    /// Permanently discard a plan's stashed commits + record.
    Drop(StashDropArgs),
    /// List the stashed plans.
    List(StashListArgs),
}

#[derive(Args, Debug)]
pub struct StashPopArgs {
    /// Stashed plan stem to restore. Optional when exactly one plan is
    /// stashed.
    pub plan: Option<String>,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct StashShowArgs {
    /// Stashed plan stem. Optional when exactly one plan is stashed.
    pub plan: Option<String>,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct StashDropArgs {
    /// Stashed plan stem. Optional when exactly one plan is stashed.
    pub plan: Option<String>,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct StashListArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct StashPushArgs {
    /// Plan stem to stash (same parsing as `clank purge`). Optional when
    /// the repo has exactly one in-flight active plan.
    pub plan: Option<String>,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Record that this plan is waiting on another; `clank status`
    /// nudges to pop once that plan finishes.
    #[arg(long = "for", value_name = "PLAN")]
    pub waiting_for: Option<String>,
    /// Also save the plan body back to the queue for re-attempt
    /// from scratch.
    #[arg(long)]
    pub to_queue: bool,
    /// Queue priority for `--to-queue` (default 500).
    #[arg(long, value_name = "N")]
    pub priority: Option<u16>,
    /// Print the plan without changing anything.
    #[arg(long = "dry-run")]
    pub dry: bool,
}

#[derive(Args, Debug)]
pub struct UnfinishArgs {
    /// Plan to unfinish: `<repo>/<stem>.md` or just `<stem>`.
    pub plan: String,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct BlockArgs {
    #[command(subcommand)]
    pub command: BlockCmd,
}

#[derive(clap::Subcommand, Debug)]
pub enum BlockCmd {
    /// Ask the human a question, and wait for the answer
    ///
    /// Only the repository's master, or a person running no agent, may
    /// ask. A reviewer writes REQUEST_CHANGES instead, and any other agent
    /// tells the master with `clank send --master`.
    Ask(BlockCreateArgs),
    /// Answer a repository question
    Answer(UnblockArgs),
    /// Read the repository's questions and their undelivered answers
    ///
    /// A delivered answer is not listed: delivery deletes it with its
    /// question.
    List(BlockListArgs),
    /// Read an answer owed to you whole, and record it delivered
    ///
    /// For an answer too long for your wake, which names this command.
    /// The answer is recorded delivered, and its block deleted, only once
    /// it was written out while your session still holds your label and
    /// the answer is still the one owed.
    Read(BlockReadArgs),
}

#[derive(Args, Debug)]
pub struct BlockCreateArgs {
    /// Block name.
    pub name: String,
    /// Question or reason for the block. `-m -` reads it from stdin.
    #[arg(short = 'm', value_name = "MSG")]
    pub message: String,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// A permission block: something you need was refused, and only the
    /// person's own message in your terminal lifts the refusal. It is
    /// answered only with `block answer --nudge`, which types the
    /// person's text into your terminal, or by the person typing it there
    /// and running `block answer --delivered`. Say in `-m` what was refused and
    /// why you need it.
    #[arg(long)]
    pub permission: bool,
    /// Your guess at the message that would lift the refusal, e.g. "yes:
    /// push repro-ci-experiment to the fork". Shown to the person as the
    /// answer's starting text; never sent unless they send it.
    #[arg(
        long,
        value_name = "TEXT",
        requires = "permission",
        conflicts_with = "suggest_file"
    )]
    pub suggest: Option<String>,
    /// Read the suggestion from a file.
    #[arg(long, value_name = "PATH", requires = "permission")]
    pub suggest_file: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct BlockListArgs {
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct BlockReadArgs {
    /// The block whose answer to read.
    pub name: String,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct TuiArgs {
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Rebuild the fold from scratch rather than from the cache.
    #[arg(long)]
    pub no_cache: bool,
}

#[derive(Args, Debug)]
pub struct RunArgs {
    /// TWO WORDS for what you are waiting on — `--desc "test run"`.
    /// What `clank tui` shows, and the name `clank attend` renews or
    /// clears the run by.
    #[arg(long, value_name = "TEXT")]
    pub desc: String,
    /// How long you expect this to take (`30s`, `5m`, `1h`; default
    /// 5m). Not a timeout — nothing is cancelled. If the work is still
    /// running past it you are woken once with a check-in, so a hang
    /// cannot hold you asleep for hours.
    #[arg(long, value_name = "DURATION", default_value = "5m",
          value_parser = crate::cli::attend::parse_expect)]
    pub expect: std::time::Duration,
    /// Agent label. Resolved from env when omitted.
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// The command to run, after `--`.
    #[arg(trailing_var_arg = true, required = true, value_name = "CMD")]
    pub command: Vec<String>,
}

#[derive(Args, Debug)]
pub struct AttendArgs {
    /// The work you are waiting on, by its name. Shell work is run with
    /// `clank run`; its `--desc` here renews that run's expectation. With
    /// `--clear`, the one entry to clear. With `--child`, defaults to the
    /// child's path.
    #[arg(value_name = "NAME")]
    pub selector: Option<String>,
    /// Attend another clank repository: a child team you wait on. Your
    /// wait wakes with a message when `--until` happens there, and once
    /// for each stall its agents' status shows (past a deadline,
    /// unreachable, no monitor, a block for a person). Only what happens
    /// after this command counts. `--repo` stays the repository whose
    /// agent attends.
    #[arg(long, value_name = "DIR")]
    pub child: Option<PathBuf>,
    /// With `--child`, what ends the attendance: `commit` (its HEAD moves:
    /// the first progress of any kind), `reply` (one of its agents
    /// messages you) or `finished` (a plan finishes there).
    #[arg(
        long,
        value_enum,
        value_name = "EVENT",
        default_value = "commit",
        requires = "child"
    )]
    pub until: AttendUntil,
    /// TWO WORDS for what you are waiting on — `--desc "test run"`. What
    /// `clank tui` shows; the name otherwise.
    #[arg(long, value_name = "TEXT")]
    pub desc: Option<String>,
    /// How long you expect this to take (`30s`, `5m`, `1h`; default
    /// 5m). Not a timeout — nothing is cancelled. If the work is still
    /// running past it you are woken once with a check-in, so a hang
    /// cannot hold you asleep for hours. The clock starts now.
    #[arg(long, value_name = "DURATION", default_value = "5m",
          value_parser = crate::cli::attend::parse_expect)]
    pub expect: std::time::Duration,
    /// Stop attending NAME, or everything when no NAME is given, and
    /// cancel the check-ins they owe.
    #[arg(long)]
    pub clear: bool,
    /// Agent label. Resolved from env when omitted.
    #[arg(long, value_name = "AGENT")]
    pub author: Option<String>,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

/// What ends an attendance on a child repository.
#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum AttendUntil {
    Commit,
    Reply,
    Finished,
}

impl From<AttendUntil> for clank_core::turn_policy::Until {
    fn from(until: AttendUntil) -> Self {
        match until {
            AttendUntil::Commit => Self::Commit,
            AttendUntil::Reply => Self::Reply,
            AttendUntil::Finished => Self::Finished,
        }
    }
}

#[derive(Args, Debug)]
#[command(group(clap::ArgGroup::new("spawn_master").required(true).args(["agent", "tool"])))]
pub struct SpawnArgs {
    /// The new team's repository: a directory that does not exist yet, or
    /// an empty one, outside every git repository. Run the same command
    /// again to finish a spawn that stopped part way.
    #[arg(value_name = "DIR")]
    pub dir: PathBuf,
    /// The master, copied by name from your agent library (`clank team
    /// agent add`): its tool, launch and initial prompt come with it.
    #[arg(long, value_name = "NAME")]
    pub agent: Option<String>,
    /// The master's tool, to define the master here instead.
    #[arg(long, value_enum)]
    pub tool: Option<ToolArg>,
    /// The master's label in the new repository. Defaults to the library
    /// name, or the tool's.
    #[arg(long, value_name = "LABEL")]
    pub label: Option<String>,
    /// Pin the model the master's tool starts on, as `clank agent add`
    /// pins one.
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// Pin the master's reasoning effort, as `clank agent add` pins one.
    #[arg(long, value_name = "EFFORT")]
    pub effort: Option<String>,
    /// A file committed at the new repository's root under its own name;
    /// repeatable. Nothing else of yours goes in.
    #[arg(long = "seed", value_name = "FILE")]
    pub seeds: Vec<PathBuf>,
    /// The master's first message, from this file (`-` reads stdin).
    #[arg(long, value_name = "FILE")]
    pub brief: PathBuf,
    /// The agent the brief asks to reply, in the invoking repo. Defaults
    /// to you when an agent runs this; a person gets no reply route
    /// without it.
    #[arg(long, value_name = "AGENT")]
    pub reply_to: Option<String>,
    /// The repo `--reply-to` names an agent of. Defaults to the
    /// invoking one.
    #[arg(long, value_name = "PATH", requires = "reply_to")]
    pub reply_repo: Option<PathBuf>,
    /// What ends your attendance on the new team, as `--until` does on
    /// `clank attend`: `reply` (its agents message you), `commit` or
    /// `finished`.
    #[arg(long, value_enum, value_name = "EVENT", default_value = "reply")]
    pub until: AttendUntil,
    /// How long you expect the team to take before that, as `--expect`
    /// does on `clank attend`: past it you are checked in on once.
    #[arg(long, value_name = "DURATION", default_value = "1h",
          value_parser = crate::cli::attend::parse_expect)]
    pub expect: std::time::Duration,
    /// Inside zellij, leave the team unopened; outside zellij it never
    /// opens on its own.
    #[arg(long)]
    pub no_open: bool,
    /// With `--tool`, the master tool's own arguments, as `clank agent add`
    /// takes them after `--`.
    #[arg(last = true, value_name = "TOOL ARGS", requires = "tool")]
    pub tool_args: Vec<String>,
}

#[derive(Args, Debug)]
pub struct UnblockArgs {
    /// Block name to answer.
    pub name: String,
    /// Answer message. `-m -` reads it from stdin.
    #[arg(short = 'm', value_name = "MSG", required_unless_present = "delivered")]
    pub message: Option<String>,
    /// Type the answer into the master's terminal as your own message, the
    /// way `clank nudge` does. Once it is submitted the block is delivered
    /// and deleted. If the outcome is unknown the block stays unresolved,
    /// and nothing is resent.
    #[arg(long, conflicts_with = "delivered")]
    pub nudge: bool,
    /// With `--nudge`: replace an outstanding nudge whose text you know did
    /// not arrive, or whose duplicate you accept, and type it again.
    #[arg(long, requires = "nudge")]
    pub resend: bool,
    /// Say the master has the answer, typing nothing: an outstanding
    /// nudge's text arrived, or you typed it into its terminal yourself.
    /// Deletes the block. A permission block you answered by typing is
    /// completed only this way.
    #[arg(long, conflicts_with = "message")]
    pub delivered: bool,
    /// Required to answer a permission block (with `--nudge`, `--resend` or
    /// `--delivered`): it lifts a refusal the agent's permission classifier
    /// made, so it must be run by a person. The name is a hint to that
    /// classifier, which refuses a command announcing it bypasses
    /// permission checks; it is not enforcement, and an agent running
    /// without the classifier can still pass it. Ordinary blocks ignore it.
    #[arg(long)]
    pub override_permission_classifier: bool,
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct PurgeArgs {
    /// Plan to purge. Accepts `<repo>/<stem>.md` or just `<stem>`.
    /// Omit to infer the single active in-flight plan, or pass
    /// `--all` to strip every `.clank/` path. Mutually exclusive
    /// with `--all`.
    pub plan: Option<String>,
    /// Strip EVERY `.clank/` path from history (plan files,
    /// finalize snapshots, AND non-plan Clank metadata like
    /// `.clank/.gitignore` and `.clank/queue/*`). Cannot be
    /// combined with a plan argument.
    #[arg(long)]
    pub all: bool,
    /// Repo root. Defaults to the cwd's git toplevel.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Write the rewritten chain to a fresh branch instead of
    /// rewriting the current branch in place. Safer — the operator
    /// can inspect / cherry-pick / diff before deciding what to do
    /// with it. Refuses if `<name>` already exists.
    #[arg(long, value_name = "NAME")]
    pub into_branch: Option<String>,
    /// Print the planned rewrite and exit 0 without moving any refs
    /// or touching the index or worktree. With `--drop` it also
    /// names the conflict a live run would stop at.
    #[arg(long = "dry-run")]
    pub dry: bool,
    /// Collapse the plan-attributed range into a single commit
    /// with the supplied message, moving commits that are not the
    /// plan's ahead of it. Not pipeable to `git rebase` —
    /// see `--dry-run` output for the planned target tree.
    #[arg(long, value_name = "MSG")]
    pub squash: Option<String>,
    /// Amend HEAD instead of building a new chain. HEAD must
    /// already be a finalize commit (paths under `.clank/finished/`
    /// and `.clank/plans/` matching the plan stem, or under
    /// `.clank/finished/` for `--all`).
    #[arg(long)]
    pub amend: bool,
    /// Skip the on-disk state cache: don't read it, don't write it.
    #[arg(long)]
    pub no_cache: bool,
    /// Drop EVERY commit attributed to the plan, including the
    /// implementation code — not just `.clank/` artifacts. The
    /// plan AND its work both vanish from history, wherever they
    /// are in it; every other commit after them is kept, in order.
    /// If one of those no longer applies without the plan, the drop
    /// stops in a `git rebase` for you to resolve and `--continue`
    /// (or `--abort`). Does NOT save the plan body —
    /// use `clank stash push --to-queue` if you want to re-queue it for
    /// another attempt. Mutually exclusive with `--all`,
    /// `--squash`, and `--amend`.
    #[arg(long)]
    pub drop: bool,
}

/// Resolve the repo root: explicit `--repo` path wins, otherwise
/// `git rev-parse --show-toplevel` from cwd. Both branches go
/// through `dunce::canonicalize` so macOS `/var → /private/var`
/// symlinks don't yield divergent identities.
pub(crate) fn resolve_repo(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    match explicit {
        Some(p) => Ok(dunce::canonicalize(p)?),
        None => resolve_cwd_repo(&std::env::current_dir()?),
    }
}

/// The repository a working directory belongs to: the git work tree
/// containing it, canonicalized. For a cwd the caller did not choose (a
/// hook payload's, a session's, the process's), which is where discovery
/// starts; an explicit `--repo` is exact and goes through
/// [`resolve_repo`]. A linked worktree is its own repository here.
pub(crate) fn resolve_cwd_repo(cwd: &Path) -> anyhow::Result<PathBuf> {
    // Discovery walks up the path as spelled, so a symlink placed in
    // another checkout would find that checkout instead.
    let real = dunce::canonicalize(cwd)?;
    let root = crate::git_io::discover_work_dir(&real)?
        .ok_or_else(|| anyhow::anyhow!("`{}` is not inside a git repository", cwd.display()))?;
    Ok(dunce::canonicalize(&root)?)
}

/// Derive the repo basename — the segment Clank uses to address
/// plans as `<basename>/<stem>.md` (e.g. in CLI args and error
/// messages). Wraps `RepoBasename::from_repo_root` so the
/// validation rule lives in one place.
pub(crate) fn repo_basename(repo: &Path) -> anyhow::Result<String> {
    clank_core::ids::RepoBasename::from_repo_root(repo)
        .map(|b| b.as_str().to_string())
        .ok_or_else(|| anyhow::anyhow!("repo path has no usable basename: {}", repo.display()))
}

#[cfg(test)]
mod reply_cli_parse_tests {
    use crate::cli::command::{Cli, Command};
    use clap::Parser;

    #[test]
    fn event_answers_survive_the_production_argument_parser_verbatim() {
        let answer = "  Answer β.\nKeep whitespace.  ";
        let cli = Cli::try_parse_from([
            "clank",
            "events",
            "ack",
            "questions@7",
            "--reply",
            answer,
            "--author",
            "codex",
        ])
        .unwrap();
        let Command::Events(super::EventsArgs {
            command: super::EventsCmd::Ack(args),
        }) = cli.command
        else {
            panic!("events ack");
        };
        assert_eq!(args.ids, ["questions@7"]);
        assert_eq!(args.reply.as_deref(), Some(answer));
        assert_eq!(args.author.as_deref(), Some("codex"));
    }
}

#[cfg(test)]
mod stash_cli_parse_tests {
    use super::{StashArgs, StashCmd};
    use crate::cli::command::{Cli, Command};
    use clap::Parser;

    /// Through the PRODUCTION tree, `clank stash …`: the settings that
    /// decide verb-vs-positional live on the `stash` command clap
    /// builds from `StashArgs`, and a flattened test root is not it.
    fn parse(argv: &[&str]) -> Result<StashArgs, clap::Error> {
        Cli::try_parse_from(["clank", "stash"].into_iter().chain(argv.iter().copied())).map(|cli| {
            match cli.command {
                Command::Stash(a) => a,
                _ => unreachable!("parsed under `stash`"),
            }
        })
    }

    /// A parent option before a verb is refused, never parsed and
    /// dropped: `--dry-run` before `drop` would otherwise run the drop
    /// (codex on 70a17f8). clap recognises the verb (it is not swallowed
    /// as the plan) and `stash::run` refuses the combination before it
    /// touches anything.
    #[test]
    fn parent_options_are_refused_when_a_verb_is_present() {
        use crate::cli::stash::refuse_parent_options;
        for argv in [
            &["--dry-run", "drop", "foo"][..],
            &["--repo", "/x", "list"],
            &["--repo", "/x", "drop", "foo"],
            &["foo", "list"],
            &["--to-queue", "pop"],
        ] {
            let parsed = parse(argv).unwrap_or_else(|e| panic!("{argv:?}: {e}"));
            assert!(parsed.command.is_some(), "{argv:?}: the verb is the verb");
            let err = refuse_parent_options(&parsed)
                .expect_err(&format!("{argv:?} must be refused"))
                .to_string();
            assert!(err.contains("after the verb"), "{argv:?}: {err}");
        }
        // Nothing before the verb: fine.
        refuse_parent_options(&parse(&["list"]).unwrap()).unwrap();
        refuse_parent_options(&parse(&["drop", "foo", "--repo", "/x"]).unwrap()).unwrap();
        // And the bare form is never refused for carrying its own options.
        refuse_parent_options(&parse(&["foo", "--dry-run", "--repo", "/x"]).unwrap()).unwrap();
    }

    #[test]
    fn the_bare_form_carries_the_push_options_and_each_verb_its_own_repo() {
        let bare = parse(&["foo", "--dry-run", "--repo", "/x"]).unwrap();
        assert!(bare.command.is_none());
        assert_eq!(bare.push.plan.as_deref(), Some("foo"));
        assert!(bare.push.dry);
        assert_eq!(bare.push.repo.as_deref(), Some(std::path::Path::new("/x")));

        let bare = parse(&[]).unwrap();
        assert!(bare.command.is_none() && bare.push.plan.is_none());
        // A verb's name is the verb, wherever it sits.
        assert!(matches!(
            parse(&["list"]).unwrap().command,
            Some(StashCmd::List(_))
        ));

        match parse(&["list", "--repo", "/x"]).unwrap().command {
            Some(StashCmd::List(a)) => {
                assert_eq!(a.repo.as_deref(), Some(std::path::Path::new("/x")))
            }
            other => panic!("expected list, got {other:?}"),
        }
        match parse(&["drop", "--repo", "/x"]).unwrap().command {
            Some(StashCmd::Drop(a)) => {
                assert!(a.plan.is_none(), "drop infers the one stash");
                assert_eq!(a.repo.as_deref(), Some(std::path::Path::new("/x")));
            }
            other => panic!("expected drop, got {other:?}"),
        }
        match parse(&["push", "foo", "--dry-run"]).unwrap().command {
            Some(StashCmd::Push(a)) => assert!(a.dry && a.plan.as_deref() == Some("foo")),
            other => panic!("expected push, got {other:?}"),
        }
    }
}

mod agent_team_cli_parse_tests {
    use super::{AgentArgs, ForkCreateArgs, TeamArgs};
    use clap::Parser;

    // `AgentArgs` / `TeamArgs` derive `Args` (they wrap a
    // subcommand), so flatten them under a test root and drop the
    // `agent` / `team` prefix from the argv.
    #[derive(Parser)]
    struct AgentT {
        #[command(flatten)]
        args: AgentArgs,
    }

    #[derive(Parser)]
    struct TeamT {
        #[command(flatten)]
        args: TeamArgs,
    }

    #[derive(Parser)]
    struct ForkT {
        #[command(flatten)]
        args: ForkCreateArgs,
    }

    #[derive(Parser)]
    struct ForkNoun {
        #[command(subcommand)]
        cmd: super::ForkCmd,
    }

    #[test]
    fn fork_recover_takes_exactly_one_of_child_or_forget() {
        let parse =
            |argv: &[&str]| ForkNoun::try_parse_from([&["t", "recover"][..], argv].concat());
        match parse(&["kimi", "--child", "ses_x"]).unwrap().cmd {
            super::ForkCmd::Recover(a) => {
                assert_eq!(
                    (a.label.as_str(), a.child.as_deref(), a.forget),
                    ("kimi", Some("ses_x"), false)
                )
            }
            other => panic!("expected recover, got {other:?}"),
        }
        assert!(matches!(
            parse(&["kimi", "--forget"]).unwrap().cmd,
            super::ForkCmd::Recover(super::ForkRecoverArgs {
                forget: true,
                child: None,
                ..
            })
        ));
        assert!(parse(&["kimi"]).is_err());
        assert!(parse(&["kimi", "--forget", "--child", "ses_x"]).is_err());
    }

    #[test]
    fn a_bare_token_can_never_be_read_as_a_fork_name() {
        // THE regression. `clank fork list` used to create a worktree,
        // a branch and forked team sessions called `list` — a silently
        // successful wrong action. No bare token parses at all now.
        assert!(
            ForkNoun::try_parse_from(["t", "list-forks-please"]).is_err(),
            "a bare name must not parse as creation"
        );
        assert!(
            matches!(
                ForkNoun::try_parse_from(["t", "list"]).unwrap().cmd,
                super::ForkCmd::List(_)
            ),
            "`list` is the subcommand"
        );
    }

    #[test]
    fn list_is_still_usable_as_a_name_when_stated_explicitly() {
        // The invariant is about AMBIGUITY, not about banning the word.
        let parsed = ForkNoun::try_parse_from(["t", "create", "list"]).unwrap();
        match parsed.cmd {
            super::ForkCmd::Create(a) => assert_eq!(a.name.as_deref(), Some("list")),
            other => panic!("expected create, got {other:?}"),
        }
    }

    #[test]
    fn create_keeps_the_pr_derived_name_rule() {
        // `--pr N` derives `pr-<N>`, so NAME is required-unless-pr —
        // the contract the noun grammar must not silently drop.
        assert!(
            ForkNoun::try_parse_from(["t", "create", "--pr", "7"]).is_ok(),
            "--pr derives the name"
        );
        assert!(
            ForkNoun::try_parse_from(["t", "create"]).is_err(),
            "without a name or --pr there is nothing to create"
        );
    }

    #[test]
    fn fork_draft_repeats_with_short_and_long_flags_in_order() {
        let t = ForkT::try_parse_from(["t", "wt", "-d", "a", "-d", "b", "--draft", "c"]).unwrap();
        assert_eq!(t.args.drafts, vec!["a", "b", "c"], "list order preserved");
    }

    #[test]
    fn agent_add_tool_is_optional_for_by_name() {
        // repo-agents-no-team: `agent add <name>` BY NAME (no
        // `--tool`) is valid (copy-down from the library).
        assert!(
            AgentT::try_parse_from(["t", "add", "claude"]).is_ok(),
            "agent add by-name (no --tool) must parse"
        );
        assert!(
            AgentT::try_parse_from(["t", "add", "claude", "--tool", "claude"]).is_ok(),
            "agent add --tool claude must parse"
        );
    }

    #[test]
    fn agent_add_accepts_review_flag() {
        // `--review` is back on `agent add` (one-step define + role).
        assert!(
            AgentT::try_parse_from(["t", "add", "claude", "--tool", "claude", "--review", "gate"])
                .is_ok(),
            "agent add --review gate must parse"
        );
        assert!(
            AgentT::try_parse_from(["t", "add", "claude", "--review", "commit"]).is_ok(),
            "agent add --review commit (by name) must parse"
        );
    }

    #[test]
    fn agent_make_master_parses() {
        assert!(
            AgentT::try_parse_from(["t", "make-master", "codex"]).is_ok(),
            "agent make-master <name> must parse"
        );
    }

    #[test]
    fn agent_set_review_parses() {
        assert!(
            AgentT::try_parse_from(["t", "set-review", "codex", "gate"]).is_ok(),
            "agent set-review <name> <tier> must parse"
        );
        assert!(
            AgentT::try_parse_from(["t", "set-review", "codex", "commit"]).is_ok(),
            "commit tier must parse"
        );
        // Bad tier is rejected by the value-enum.
        assert!(
            AgentT::try_parse_from(["t", "set-review", "codex", "nope"]).is_err(),
            "invalid tier must be rejected"
        );
    }

    #[test]
    fn standby_is_a_review_setting_on_add_and_set_review() {
        assert!(AgentT::try_parse_from(["t", "set-review", "codex", "standby"]).is_ok());
        assert!(AgentT::try_parse_from(["t", "add", "sb", "--review", "standby"]).is_ok());
        assert_eq!(
            crate::cli::teams_config::ReviewKind::from(crate::cli::ReviewKindArg::Standby),
            crate::cli::teams_config::ReviewKind::Standby
        );
    }

    #[test]
    fn team_repo_subcommands_are_removed() {
        // repo-agents-no-team: team {add,set-master,show <none>} are gone
        // (they moved to `clank agent …`). `team remove` is back, naming a
        // saved team (`cli-one-word-one-meaning`).
        assert!(
            TeamT::try_parse_from(["t", "add", "codex"]).is_err(),
            "team add must no longer be a subcommand"
        );
        assert!(
            TeamT::try_parse_from(["t", "set-master", "codex"]).is_err(),
            "team set-master must no longer be a subcommand"
        );
        // `team show` now REQUIRES a template name (global only).
        assert!(
            TeamT::try_parse_from(["t", "show"]).is_err(),
            "team show now requires a <name>"
        );
        assert!(TeamT::try_parse_from(["t", "show", "dev"]).is_ok());
    }

    #[test]
    fn team_create_is_removed() {
        assert!(
            TeamT::try_parse_from(["t", "create", "dev"]).is_err(),
            "team create must no longer be a subcommand"
        );
    }

    #[test]
    fn team_library_subcommands_still_parse() {
        assert!(TeamT::try_parse_from(["t", "save", "dev"]).is_ok());
        assert!(TeamT::try_parse_from(["t", "save", "dev", "--force"]).is_ok());
        assert!(TeamT::try_parse_from(["t", "list"]).is_ok());
        assert!(TeamT::try_parse_from(["t", "remove", "dev"]).is_ok());
        assert!(TeamT::try_parse_from(["t", "remove", "dev", "--force"]).is_ok());
    }
}
