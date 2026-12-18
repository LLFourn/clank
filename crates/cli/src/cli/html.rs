//! `clank html` — render the event log + current status to a
//! static HTML site at `.clank/html/`.
//!
//! Single-shot build: gather status, fold the timeline, render
//! one page per commit. No server, no watcher (yet — see the
//! plan's "Out of scope"). With `--open`, launches the host's
//! file:// opener against the generated `index.html`.

use std::collections::BTreeMap;
use std::path::Path;

use clank_core::feedback_body::FeedbackBody;
use clank_core::ids::CommitSha;
use clank_core::repo_state::LogEvent;
use clank_core::vocab::Verdict;
use clank_core::wait::PlanWorkState;

use super::{HtmlArgs, HtmlCmd, repo_basename, resolve_repo};
use crate::cli::status::StatusSnapshot;

/// Bump when the rendered markup, CSS, JS, or output
/// directory layout under `.clank/html/` changes shape. A
/// bump forces a full rebuild of every per-commit and
/// per-plan page on the next `clank html` invocation.
///
/// 4: diffs are bounded — a deleted file's body and a binary's bytes
/// are never fetched, and what is shown spends a rendered-byte
/// budget. Pages already on disk hold the unbounded rendering, which
/// on one repo was 166 GB across 661 files.
///
/// 5: the budget is spent per rendered element and the named rows
/// carry their own class, so a page built by 4 has both the wrong
/// markup and a ceiling it could exceed.
///
/// 6: run boundaries and recorded durations change finished-plan markup;
/// rebuild older pages once rather than retaining stale partial projections.
///
/// 7: markdown math renders as MathML, so prose holding `$…$` or `\(…\)`
/// changes markup.
///
/// 3: markdown destinations are checked against an allow-list and
/// raw HTML is escaped rather than dropped. Without the bump, a page
/// already on disk keeps the rendering it was built with — including
/// live `javascript:` links — because only missing pages and the top
/// ten commits are rewritten (codex on 2709ac1).
const BUILDER_VERSION: &str = "7";
const TOP_N_FEEDBACK_RECHECK: usize = 10;

pub async fn run(args: HtmlArgs) -> anyhow::Result<()> {
    let repo = resolve_repo(args.repo.as_deref())?;
    let basename = repo_basename(&repo)?;
    let out_dir = repo.join(".clank/html");
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let progress = Progress::new(args.quiet);

    // `clank html open <target>` (without --print) launches the browser.
    // Route it through the loading-page flow so a slow first build shows the
    // browser a live progress page IMMEDIATELY instead of nothing.
    if let Some(HtmlCmd::Open(open_args)) = &args.command
        && !open_args.print
    {
        return run_open(
            &repo,
            &basename,
            &out_dir,
            home.as_deref(),
            args.rebuild,
            &progress,
            open_args,
        )
        .await;
    }

    // Otherwise: build first, then note the output (bare `clank html`) or
    // print the resolved target path (`open --print`).
    build_site(
        &repo,
        &basename,
        &out_dir,
        home.as_deref(),
        args.rebuild,
        &progress,
        None,
    )
    .await?;
    progress.finish();

    // Under `--print`, stdout must contain ONLY the resolved path so
    // callers can use `$(clank html open <plan> --print)` verbatim; the
    // build-info line goes to stderr (codex dfe596d).
    if let Some(HtmlCmd::Open(open_args)) = &args.command {
        eprintln!("wrote {}", out_dir.display());
        let target = resolve_open_target(&repo, &basename, &out_dir, open_args).await?;
        println!("{}", target.display());
    } else {
        println!("wrote {}", out_dir.display());
    }
    Ok(())
}

/// The browser-launch path of `clank html open`. Fast when the target page
/// already exists (build → open); for a missing target (the slow first-time
/// case) it opens the browser on a live [`LoadingPage`] FIRST, then builds
/// behind it — the page auto-redirects into the report when the build lands,
/// or shows an error state if it fails (the only feedback when the TUI spawns
/// this detached).
async fn run_open(
    repo: &Path,
    basename: &str,
    out_dir: &Path,
    home: Option<&Path>,
    rebuild: bool,
    progress: &Progress,
    open_args: &crate::cli::HtmlOpenArgs,
) -> anyhow::Result<()> {
    let target = resolve_open_target_path(repo, basename, out_dir, open_args).await?;

    if target.exists() {
        build_site(repo, basename, out_dir, home, rebuild, progress, None).await?;
        progress.finish();
        println!("wrote {}", out_dir.display());
        return launch_opener(&target);
    }

    // First-ever open: the html dir doesn't exist yet and the loading page
    // is written+opened BEFORE build_site creates it. Ensure it up front so
    // the browser lands on a real file (codex 825cb42).
    std::fs::create_dir_all(out_dir)?;
    let loading = LoadingPage::new(
        out_dir.join("_loading.html"),
        target_rel_url(out_dir, &target),
        open_target_label(open_args),
    );
    launch_opener(&loading.path)?;
    println!("wrote {}", out_dir.display());
    match build_site(
        repo,
        basename,
        out_dir,
        home,
        rebuild,
        progress,
        Some(&loading),
    )
    .await
    {
        Ok(()) if target.exists() => {
            progress.finish();
            loading.finish_ok();
            Ok(())
        }
        Ok(()) => {
            progress.finish();
            loading.finish_err(
                "that page isn't part of the built site yet — run `clank html --rebuild`",
            );
            Ok(())
        }
        Err(e) => {
            progress.finish();
            loading.finish_err(&format!("build failed: {e}"));
            Err(e)
        }
    }
}

/// The target page RELATIVE to the html root, for the loading page's
/// redirect meta — `_loading.html` and the target both live under `out_dir`,
/// so the redirect must be `commit/<sha>.html` (relative), never absolute or
/// wrong-based (a classic file:// bug). Forward slashes on every platform.
fn target_rel_url(out_dir: &Path, target: &Path) -> String {
    target
        .strip_prefix(out_dir)
        .unwrap_or(target)
        .to_string_lossy()
        .replace('\\', "/")
}

/// A short label for the open target: `commit a1b2c3d` / `plan foo`.
fn open_target_label(args: &crate::cli::HtmlOpenArgs) -> String {
    if let Some(sha) = &args.commit {
        format!("commit {}", &sha[..sha.len().min(9)])
    } else if let Some(plan) = &args.plan {
        format!("plan {plan}")
    } else if let Some(name) = &args.queue {
        format!("queued plan {name}")
    } else if let Some(name) = &args.stash {
        format!("stashed plan {name}")
    } else {
        "the report".to_string()
    }
}

/// Generate the HTML site into `out_dir` (quietly), via the same
/// `build_site` core `run()` uses. `home` is explicit so
/// in-process callers (tests) control user-scope resolution
/// without reading `$HOME`. Plan: dogfood-init-setup-in-tests
/// (Phase B).
pub async fn generate(
    repo: &Path,
    out_dir: &Path,
    home: Option<&Path>,
    rebuild: bool,
) -> anyhow::Result<()> {
    let basename = repo_basename(repo)?;
    let progress = Progress::new(true);
    build_site(repo, &basename, out_dir, home, rebuild, &progress, None).await
}

/// Resolve the target file the browser (or `--print`) lands on.
/// When `plan` is set, returns `<out_dir>/plan/<stem>.html` after
/// resolving the plan name via the shared `plan_resolve` helper —
/// errors with the established "not a known plan" diagnostic on
/// miss (parity with `clank diff <plan>`). When `plan` is None,
/// returns `<out_dir>/index.html` (current backward-compat).
async fn resolve_open_target(
    repo: &Path,
    basename: &str,
    out_dir: &Path,
    args: &crate::cli::HtmlOpenArgs,
) -> anyhow::Result<std::path::PathBuf> {
    let page = resolve_open_target_path(repo, basename, out_dir, args).await?;
    // Commit target outside the incremental window has no built page — error
    // with a rebuild hint rather than opening a 404 (the browser-launch path
    // handles the same case via the loading page's error state instead).
    if args.commit.is_some() && !page.exists() {
        let name = page
            .file_stem()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        anyhow::bail!(
            "no HTML page for commit {} yet (outside the incremental window) — run `clank html --rebuild`",
            &name[..name.len().min(12)]
        );
    }
    Ok(page)
}

/// Resolve the target page PATH without checking that it exists yet (the
/// loading-page flow may be about to build it). Short shas / plan names are
/// resolved to their full page path.
async fn resolve_open_target_path(
    repo: &Path,
    basename: &str,
    out_dir: &Path,
    args: &crate::cli::HtmlOpenArgs,
) -> anyhow::Result<std::path::PathBuf> {
    if let Some(raw) = args.commit.as_deref() {
        let sha = crate::git_io::resolve_commit(repo, raw)
            .ok_or_else(|| anyhow::anyhow!("not a known commit: `{raw}`"))?;
        return Ok(out_dir.join(format!("commit/{}.html", sha.as_str())));
    }
    if let Some(handle) = args.queue.as_deref() {
        // Pages are keyed by FILE STEM, the one handle unique per entry;
        // a bare name still works while it names one file.
        let entry = crate::cli::queue::resolve_entry(repo, handle)?;
        return Ok(out_dir.join(queue_page_for_stem(&entry.file_stem())));
    }
    if let Some(name) = args.stash.as_deref() {
        let known = crate::cli::stash::scan_stash(repo)
            .into_iter()
            .any(|(stem, _)| stem == name);
        if !known {
            anyhow::bail!("`{name}` is not stashed (see `clank stash list`)");
        }
        return Ok(out_dir.join(stash_page_for_stem(name)));
    }
    match args.plan.as_deref() {
        Some(raw) => {
            let state =
                crate::rebuild::rebuild_repo_with_policy(repo, crate::rebuild::CachePolicy::Use)
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("failed to fold repo `{}`: {e}", repo.display())
                    })?;
            let key = crate::cli::plan_resolve::resolve_plan(&state, basename, Some(raw))?;
            Ok(out_dir.join(format!("plan/{}.html", key.as_str())))
        }
        None => Ok(out_dir.join("index.html")),
    }
}

/// Relative generated-page locations for identities already resolved
/// by the queue or stash. The web status frame and the HTML writer use
/// these same paths, so a browser link cannot target a different entry.
pub(crate) fn queue_page_for_stem(stem: &str) -> String {
    format!("queue/{stem}.html")
}

pub(crate) fn stash_page_for_stem(stem: &str) -> String {
    format!("stash/{stem}.html")
}

/// Queue pages — always fully re-rendered: the queue changes without
/// commits (add/remove/promote/reprioritise), the files are few and
/// cheap, and wiping the dir first drops pages for items that left the
/// queue. One page per FILE, keyed by the file stem: two files can
/// parse to one name (and one priority), and a name-keyed page would
/// be the last writer's. Returns the entries the pages were written
/// for, in queue order.
fn write_queue_pages(
    repo: &Path,
    out_dir: &Path,
) -> anyhow::Result<Vec<crate::cli::queue::QueueEntry>> {
    let queue_entries = crate::cli::queue::scan_queue(repo);
    let queue_dir = out_dir.join("queue");
    let _ = std::fs::remove_dir_all(&queue_dir);
    std::fs::create_dir_all(&queue_dir)?;
    for entry in &queue_entries {
        let body = std::fs::read_to_string(&entry.path).unwrap_or_default();
        let page = render_queue_page(&entry.name, entry.priority, &body);
        std::fs::write(out_dir.join(queue_page_for_stem(&entry.file_stem())), page)?;
    }
    Ok(queue_entries)
}

/// The command-line target for opening a plan/commit/queue page in the
/// browser.
pub enum HtmlOpenTarget<'a> {
    Plan(&'a str),
    Commit(&'a str),
    Queue(&'a str),
    Stash(&'a str),
}

/// Build the argv (after the program name) the TUI spawns to open a
/// plan/commit page: `html --repo <repo> --quiet open <target>`. The parent
/// `html` flags (`--repo`, `--quiet`) MUST precede the `open` subcommand —
/// clap parses them at the parent, so `open <plan> --quiet` fails. Pure and
/// pinned by `html_open_argv_parses` so a flags-after-subcommand regression
/// fails at build time rather than silently at runtime (the TUI spawns
/// detached with nulled output). See `status_tui`'s overlay handler.
/// `rebuild` forces a full re-render (parent `--rebuild`) — used when the
/// target's incremental page is missing so the open still succeeds.
pub fn html_open_argv(repo: &Path, target: HtmlOpenTarget, rebuild: bool) -> Vec<String> {
    let mut argv = vec![
        "html".to_string(),
        "--repo".to_string(),
        repo.to_string_lossy().into_owned(),
        "--quiet".to_string(),
    ];
    if rebuild {
        argv.push("--rebuild".to_string());
    }
    argv.push("open".to_string());
    match target {
        HtmlOpenTarget::Plan(stem) => argv.push(stem.to_string()),
        HtmlOpenTarget::Commit(sha) => {
            argv.push("--commit".to_string());
            argv.push(sha.to_string());
        }
        HtmlOpenTarget::Queue(name) => {
            argv.push("--queue".to_string());
            argv.push(name.to_string());
        }
        HtmlOpenTarget::Stash(name) => {
            argv.push("--stash".to_string());
            argv.push(name.to_string());
        }
    }
    argv
}

async fn build_site(
    repo: &Path,
    basename: &str,
    out_dir: &Path,
    home: Option<&Path>,
    mut force_rebuild: bool,
    progress: &Progress,
    loading: Option<&LoadingPage>,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(out_dir)?;
    std::fs::create_dir_all(out_dir.join("commit"))?;
    std::fs::create_dir_all(out_dir.join("plan"))?;

    let status = StatusSnapshot::build_async(
        repo,
        basename,
        home,
        crate::rebuild::CachePolicy::Use,
        None,
        false,
    )
    .await?;

    let head_sha = head_sha(repo)?;

    // Decide whether we can do an incremental fold from the
    // prior built head. Requirements: (1) not --rebuild, (2)
    // existing index has a marker, (3) cached event log on
    // disk, (4) prev_head is a strict ancestor of head_sha.
    //
    // A stale prior build (version mismatch) is upgraded to
    // a full rebuild here, so every per-commit and per-plan
    // page on disk is rewritten under the new builder
    // version's markup/CSS/JS/layout.
    let prior_head = if force_rebuild {
        None
    } else {
        match read_prior_build(out_dir) {
            PriorBuild::Fresh { sha } => Some(sha),
            PriorBuild::Stale => {
                force_rebuild = true;
                None
            }
            PriorBuild::None => None,
        }
    };
    // Three cases for the event log:
    //
    // 1. Cache hit, prev == head: feedback-only rebuild
    //    (e.g. a new FINISHED landed but no new commit).
    //    Reuse the cached events verbatim; no fold needed.
    // 2. Cache hit, prev is a strict ancestor of head:
    //    incremental slice via rebuild_from(prev, head),
    //    appended to the cached log.
    // 3. Otherwise (cache miss / --rebuild / not an
    //    ancestor): full fold from root.
    //
    // We also retain the PRIOR event list so the top-N
    // feedback re-check below targets the prior timeline's
    // top — not the current one. After a slice that adds
    // more than TOP_N commits, the prior top commits drop
    // out of the new top-N, but their feedback may still
    // have changed and we need to refresh those pages.
    let cached_prior = read_events_cache(out_dir);
    let (events, prior_events): (Vec<LogEvent>, Option<Vec<LogEvent>>) =
        match (prior_head.as_deref(), head_sha.as_ref(), cached_prior) {
            (Some(prev), Some(head), Some(prior_events)) if prev == head.as_str() => {
                (prior_events.clone(), Some(prior_events))
            }
            (Some(prev), Some(head), Some(prior_events))
                if prev_is_ancestor(repo, prev, head.as_str()) =>
            {
                let prev_sha = clank_core::ids::CommitSha::parse(prev)
                    .map_err(|e| anyhow::anyhow!("parse prior head sha `{prev}`: {e}"))?;
                let (_state, slice) =
                    crate::rebuild::rebuild_from(repo, Some(&prev_sha), head).await?;
                let mut combined = prior_events.clone();
                combined.extend(slice);
                (combined, Some(prior_events))
            }
            (_, Some(head), _) => {
                let (_state, events) = crate::rebuild::rebuild_from(repo, None, head).await?;
                (events, None)
            }
            _ => (Vec::new(), None),
        };

    let event_shas: Vec<CommitSha> = events.iter().map(event_sha).cloned().collect();
    let reviews = collect_reviews(repo, &event_shas);
    let subjects = collect_subjects(repo, head_sha.as_ref());

    // Common shared CSS file.
    std::fs::write(out_dir.join("style.css"), css())?;

    // Persist the event log so the next incremental run can
    // skip the full fold.
    write_events_cache(out_dir, &events)?;

    // Stash pages — same always-rebuild policy as queue pages (the stash
    // changes without branch commits; wiping drops pages for popped/
    // dropped items). The body comes from THE RECORD'S OWN protective ref
    // (the ref-path contract) and the commits are listed inline — they
    // are off the branch, so no commit pages exist to link.
    let stash_items = crate::cli::stash::scan_stash(repo);
    let stash_out = out_dir.join("stash");
    let _ = std::fs::remove_dir_all(&stash_out);
    std::fs::create_dir_all(&stash_out)?;
    for (stem, record) in &stash_items {
        let body = crate::git_io::resolve_commit(repo, &record.git_ref)
            .and_then(|tip| {
                let rel = crate::init_facts::plan_md_rel(stem);
                crate::git_io::show_blob(repo, &tip, Path::new(&rel)).ok()
            })
            .unwrap_or_default();
        let commits: Vec<(String, String)> = record
            .shas
            .iter()
            .filter_map(|sha| {
                let key = crate::lifecycle::CommitSha::parse(sha).ok()?;
                let subject = crate::git_io::commit_subject_at(repo, &key).unwrap_or_default();
                Some((sha[..7.min(sha.len())].to_string(), subject))
            })
            .collect();
        let page = render_stash_page(stem, record.waiting_for.as_deref(), &commits, &body);
        std::fs::write(out_dir.join(stash_page_for_stem(stem)), page)?;
    }

    let queue_entries = write_queue_pages(repo, out_dir)?;

    // Index page — always full re-render so the status header,
    // verdict marks, and umbrella grouping reflect current
    // state regardless of slice contents.
    let head_str = head_sha.as_ref().map(|s| s.as_str());
    let index_html = render_index(
        &IndexHeader::of(&status),
        &stash_items,
        &queue_entries,
        &events,
        &reviews,
        &subjects,
        head_str,
    );
    std::fs::write(out_dir.join("index.html"), index_html)?;

    // Per-commit pages: write every commit whose page is
    // missing on disk + the top-N most-recent events of the
    // PRIOR timeline (their feedback may have updated even
    // if a fat slice has since pushed them out of the
    // current top-N). On a full rebuild (no prior cache) the
    // top-N of the current events is used — equivalent to
    // the prior, since they overlap.
    let top_n_source: &[LogEvent] = prior_events.as_deref().unwrap_or(&events);
    let top_n_sha_set: std::collections::HashSet<String> = top_n_source
        .iter()
        .rev()
        .take(TOP_N_FEEDBACK_RECHECK)
        .map(|e| event_sha(e).as_str().to_string())
        .collect();
    let writes_needed: Vec<&LogEvent> = events
        .iter()
        .filter(|e| {
            if force_rebuild {
                return true;
            }
            let s = event_sha(e).as_str();
            let exists = out_dir.join(format!("commit/{s}.html")).exists();
            !exists || top_n_sha_set.contains(s)
        })
        .collect();

    // Plan-page set. Hoisted above the commit write loop (it only needs
    // `events` + `writes_needed`) so the loading page can announce a single
    // accurate page total up front.
    //
    // On full rebuild every page is rewritten. On incremental, affected =
    // (slice plans) ∪ (plans whose commits are in writes_needed). The second
    // term covers feedback-only rebuilds at the same HEAD: a new review on a
    // top-N commit changes the verdict marks that the plan page also renders,
    // so the page must refresh too. Cost: an unrelated slice re-renders plan
    // pages whose commits happen to be in top-N — acceptable; they age out of
    // top-N quickly and the output is identical when reviews didn't change.
    let plan_buckets = collect_plan_buckets(&events);
    let affected: std::collections::HashSet<String> = if force_rebuild {
        plan_buckets.keys().cloned().collect()
    } else {
        writes_needed
            .iter()
            .filter_map(|e| event_plan(e).map(str::to_string))
            .collect()
    };
    let plan_writes: Vec<(&String, &PlanLifecycle)> = plan_buckets
        .iter()
        .filter(|(stem, _)| affected.contains(stem.as_str()))
        .collect();

    // Total pages = index (already written above) + commit pages + plan
    // pages. Count the index as the first tick.
    if let Some(l) = loading {
        l.set_total(1 + writes_needed.len() + plan_writes.len());
        l.tick();
    }

    progress.begin("writing pages", writes_needed.len());
    for (i, event) in writes_needed.iter().enumerate() {
        let sha = event_sha(event);
        let path = out_dir.join(format!("commit/{}.html", sha.as_str()));
        let page = render_commit_page(repo, event, &reviews);
        std::fs::write(&path, page)?;
        progress.tick(i + 1);
        if let Some(l) = loading {
            l.tick();
        }
    }
    progress.end();

    // Plan pages. One per active or finished plan.
    progress.begin("writing plan pages", plan_writes.len());
    for (i, (stem, lifecycle)) in plan_writes.iter().enumerate() {
        let plan_events: Vec<LogEvent> = events
            .iter()
            .filter(|e| event_plan(e) == Some(stem.as_str()))
            .cloned()
            .collect();
        let page = render_plan_page(
            repo,
            stem.as_str(),
            **lifecycle,
            &plan_events,
            &reviews,
            &subjects,
            status
                .active_plan
                .as_ref()
                .filter(|p| p.plan.as_str() == stem.as_str()),
        );
        std::fs::write(out_dir.join(format!("plan/{stem}.html")), page)?;
        progress.tick(i + 1);
        if let Some(l) = loading {
            l.tick();
        }
    }
    progress.end();

    Ok(())
}

fn events_cache_path(out_dir: &Path) -> std::path::PathBuf {
    out_dir.join("events.json")
}

fn read_events_cache(out_dir: &Path) -> Option<Vec<LogEvent>> {
    let body = std::fs::read_to_string(events_cache_path(out_dir)).ok()?;
    serde_json::from_str(&body).ok()
}

fn write_events_cache(out_dir: &Path, events: &[LogEvent]) -> anyhow::Result<()> {
    let body = serde_json::to_string(events)?;
    std::fs::write(events_cache_path(out_dir), body)?;
    Ok(())
}

/// What the prior `clank html` build left on disk, from
/// `build_site`'s point of view.
enum PriorBuild {
    /// No prior index.html, or its meta tags are unreadable
    /// — cold build.
    None,
    /// Prior index exists but its builder version doesn't
    /// match ours. The rendered markup/CSS/JS/layout has
    /// since changed shape; existing per-commit and per-plan
    /// pages on disk are stale and must be rewritten.
    Stale,
    /// Prior index matches our builder version. `sha` is the
    /// last-built head — eligible for incremental fold if
    /// it's an ancestor of the current head.
    Fresh { sha: String },
}

/// Inspect `.clank/html/index.html` and classify the prior
/// build.
fn read_prior_build(out_dir: &Path) -> PriorBuild {
    let Ok(body) = std::fs::read_to_string(out_dir.join("index.html")) else {
        return PriorBuild::None;
    };
    let Some(version) = meta_value(&body, "clank:builder-version") else {
        return PriorBuild::None;
    };
    if version != BUILDER_VERSION {
        return PriorBuild::Stale;
    }
    match meta_value(&body, "clank:last-built-sha") {
        Some(sha) => PriorBuild::Fresh { sha },
        None => PriorBuild::None,
    }
}

fn meta_value(html: &str, name: &str) -> Option<String> {
    let needle = format!("name=\"{name}\"");
    let pos = html.find(&needle)?;
    let tag_start = html[..pos].rfind('<')?;
    let tag_end = html[tag_start..].find('>')?;
    let tag = &html[tag_start..tag_start + tag_end];
    let content_marker = "content=\"";
    let content_pos = tag.find(content_marker)?;
    let after = &tag[content_pos + content_marker.len()..];
    let close = after.find('"')?;
    Some(after[..close].to_string())
}

fn prev_is_ancestor(repo: &Path, prev: &str, head: &str) -> bool {
    // Unparseable shas → not-ancestor, matching the old merge-base
    // exit-1 behavior.
    let (Ok(prev), Ok(head)) = (CommitSha::parse(prev), CommitSha::parse(head)) else {
        return false;
    };
    crate::git_io::is_ancestor(repo, &prev, &head).unwrap_or(false)
}

/// Stderr progress bar. No-op when stderr isn't a TTY or
/// `--quiet` was passed.
struct Progress {
    enabled: bool,
}

impl Progress {
    fn new(quiet: bool) -> Self {
        use std::io::IsTerminal;
        Self {
            enabled: !quiet && std::io::stderr().is_terminal(),
        }
    }
    fn begin(&self, label: &str, total: usize) {
        if !self.enabled || total == 0 {
            return;
        }
        eprint!("clank html: {label} 0/{total}\r");
        let _ = std::io::Write::flush(&mut std::io::stderr());
    }
    fn tick(&self, done: usize) {
        if !self.enabled {
            return;
        }
        eprint!("clank html: writing pages {done}\r");
        let _ = std::io::Write::flush(&mut std::io::stderr());
    }
    fn end(&self) {
        if !self.enabled {
            return;
        }
        eprint!("\x1b[2K\r");
        let _ = std::io::Write::flush(&mut std::io::stderr());
    }
    fn finish(&self) {
        if !self.enabled {
            return;
        }
        eprint!("\x1b[2K\r");
    }
}

/// The state the loading page renders. `clank html open` opens the browser
/// on this page before the (slow, first-time) build and rewrites it as the
/// build advances, so the browser has immediate feedback and auto-redirects
/// into the finished report.
enum LoadingState<'a> {
    /// Build hasn't reported a page total yet.
    Preparing,
    /// `done` of `total` pages written.
    Building { done: usize, total: usize },
    /// Build finished; `url` is the target page RELATIVE to the html root.
    Done { url: &'a str },
    /// Build failed / the target page was never produced.
    Error { message: &'a str },
}

/// Number of cells in the block progress bar.
const BAR_CELLS: usize = 28;

/// Render the self-contained loading page (inline CSS, system monospace —
/// file:// is offline). A "phosphor console" watching the build happen live:
/// warm near-black ground, one amber-phosphor accent, a block progress bar,
/// a ring spinner. Dark bg is set inline on `<html>` + `color-scheme:dark`
/// so the 1s meta-refresh never white-flashes; every animation is a clean 1s
/// loop so a reload restarts it seamlessly. Pure — unit-tested.
fn render_loading_page(label: &str, state: LoadingState) -> String {
    // State drives the `<head>` refresh directive + the accent colour.
    let (head_refresh, accent, is_error) = match &state {
        LoadingState::Preparing | LoadingState::Building { .. } => (
            "<meta http-equiv=\"refresh\" content=\"1\">".to_string(),
            "#ffb454",
            false,
        ),
        LoadingState::Done { url } => (
            format!(
                "<meta http-equiv=\"refresh\" content=\"0; url={}\">",
                esc(url)
            ),
            "#ffb454",
            false,
        ),
        // Error: NO refresh — stop the loop so it isn't an infinite spinner.
        LoadingState::Error { .. } => (String::new(), "#f26d6d", true),
    };

    // The bar + count + status line differ per state.
    let (filled, empty, count, status) = match &state {
        LoadingState::Preparing => (
            0usize,
            BAR_CELLS,
            "preparing…".to_string(),
            "reading the repository",
        ),
        LoadingState::Building { done, total } => {
            let total = (*total).max(1);
            let done = (*done).min(total);
            let filled = (done * BAR_CELLS).div_ceil(total).min(BAR_CELLS);
            (
                filled,
                BAR_CELLS - filled,
                format!("{done} / {total} pages"),
                "building the site",
            )
        }
        LoadingState::Done { .. } => (BAR_CELLS, 0, "done".to_string(), "opening your report"),
        LoadingState::Error { message } => (0, BAR_CELLS, "failed".to_string(), *message),
    };
    let bar = format!(
        "<span class=\"fill\">{}</span><span class=\"track\">{}</span>",
        "\u{2593}".repeat(filled),
        "\u{2591}".repeat(empty),
    );
    // The spinner glyph: a rotating ring while working; ✓ done; ✗ error.
    let glyph = match &state {
        LoadingState::Done { .. } => "<span class=\"done-mark\">\u{2713}</span>",
        LoadingState::Error { .. } => "<span class=\"err-mark\">\u{2717}</span>",
        _ => "<span class=\"ring\"></span>",
    };

    format!(
        r##"<!doctype html>
<html lang="en" style="background:#0b0b0d">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="dark">
{head_refresh}
<title>clank · building…</title>
<style>
:root {{
  --bg:#0b0b0d; --fg:#e8e4d8; --dim:#6b6660; --accent:{accent}; --track:#1c1a17;
}}
* {{ box-sizing:border-box; }}
html,body {{ height:100%; margin:0; background:var(--bg); }}
body {{
  color:var(--fg);
  font:15px/1.5 ui-monospace,"SF Mono","JetBrains Mono","Cascadia Code",Menlo,Consolas,monospace;
  display:grid; place-items:center;
  /* faint phosphor vignette + grain */
  background:
    radial-gradient(120% 90% at 50% 0%, rgba(255,180,84,.05), transparent 60%),
    var(--bg);
}}
body::after {{ /* subtle grain */
  content:""; position:fixed; inset:0; pointer-events:none; opacity:.035;
  background-image:url("data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' width='120' height='120'><filter id='n'><feTurbulence type='fractalNoise' baseFrequency='.9' numOctaves='2'/></filter><rect width='100%' height='100%' filter='url(%23n)'/></svg>");
}}
.card {{ width:min(90vw,560px); padding:8px 4px; }}
.brand {{ color:var(--dim); letter-spacing:.28em; text-transform:uppercase; font-size:11px; }}
.brand b {{ color:var(--accent); font-weight:600; }}
.brand .cur {{ display:inline-block; width:.5em; height:1em; vertical-align:-.15em;
  background:var(--accent); margin-left:.15em; animation:blink 1s steps(2) infinite;
  box-shadow:0 0 8px var(--accent); }}
.target {{ margin:26px 0 22px; font-size:14px; color:var(--dim); }}
.target b {{ color:var(--fg); font-weight:500; }}
.meter {{ display:flex; align-items:center; gap:16px; }}
.ring {{ width:20px; height:20px; border-radius:50%; flex:0 0 auto;
  background:conic-gradient(var(--accent) 0 90deg, transparent 90deg 360deg);
  -webkit-mask:radial-gradient(circle 6px, transparent 98%, #000 100%);
          mask:radial-gradient(circle 6px, transparent 98%, #000 100%);
  animation:spin 1s linear infinite; filter:drop-shadow(0 0 5px var(--accent)); }}
.done-mark,.err-mark {{ width:20px; text-align:center; font-size:18px; }}
.done-mark {{ color:var(--accent); text-shadow:0 0 8px var(--accent); }}
.err-mark {{ color:var(--accent); text-shadow:0 0 8px var(--accent); }}
.bar {{ font-size:15px; letter-spacing:1px; white-space:nowrap; overflow:hidden; }}
.bar .fill {{ color:var(--accent); text-shadow:0 0 6px var(--accent);
  animation:pulse 1s ease-in-out infinite; }}
.bar .track {{ color:var(--track); }}
.count {{ margin-top:14px; font-size:26px; color:var(--fg); font-weight:500;
  text-shadow:0 0 10px rgba(255,180,84,.15); }}
.count.err {{ color:var(--accent); }}
.status {{ margin-top:6px; color:var(--dim); font-size:13px; }}
.foot {{ margin-top:34px; color:var(--dim); font-size:11px; opacity:.7; }}
@keyframes spin {{ to {{ transform:rotate(360deg); }} }}
@keyframes pulse {{ 0%,100%{{opacity:.72}} 50%{{opacity:1}} }}
@keyframes blink {{ 50%{{opacity:0}} }}
</style>
</head>
<body>
<main class="card">
  <div class="brand"><b>clank</b> · html report<span class="cur"></span></div>
  <div class="target">rendering&nbsp;&nbsp;<b>{label}</b></div>
  <div class="meter">{glyph}<div class="bar">{bar}</div></div>
  <div class="count{count_err}">{count}</div>
  <div class="status">{status}</div>
  <div class="foot">this page turns into your report automatically — no need to reload.</div>
</main>
<script>
// Watchdog: if the build dies without writing an error state, stop spinning
// after 60s and tell the reader where to look (the process is detached).
setTimeout(function(){{
  if(!document.querySelector('meta[http-equiv="refresh"]')) return;
  document.title='clank · still building';
}}, 60000);
</script>
</body>
</html>
"##,
        head_refresh = head_refresh,
        accent = accent,
        label = esc(label),
        glyph = glyph,
        bar = bar,
        count = esc(&count),
        count_err = if is_error { " err" } else { "" },
        status = esc(status),
    )
}

/// The live loading page for one `clank html open`: opened in the browser
/// before the build, rewritten (throttled to ~1s, matching the page's own
/// meta-refresh) as the build advances, then finalized to a redirect (or an
/// error). Interior mutability so `build_site` can drive it through a shared
/// reference. Writes are atomic (temp + rename) so a refresh never catches a
/// half-written file.
pub(crate) struct LoadingPage {
    path: std::path::PathBuf,
    /// The target page, RELATIVE to the html root (e.g. `commit/<sha>.html`).
    target_rel: String,
    label: String,
    total: std::cell::Cell<usize>,
    done: std::cell::Cell<usize>,
    last_write: std::cell::Cell<Option<std::time::Instant>>,
}

impl LoadingPage {
    /// Create + write the initial "preparing" page.
    fn new(path: std::path::PathBuf, target_rel: String, label: String) -> Self {
        let lp = LoadingPage {
            path,
            target_rel,
            label,
            total: std::cell::Cell::new(0),
            done: std::cell::Cell::new(0),
            last_write: std::cell::Cell::new(None),
        };
        lp.write(render_loading_page(&lp.label, LoadingState::Preparing));
        lp
    }

    /// Record the page total once the build knows it (writes immediately).
    fn set_total(&self, total: usize) {
        self.total.set(total);
        self.render_progress(std::time::Instant::now());
    }

    /// One page written. Rewrites the loading page at most once per second
    /// (its own refresh cadence) — see [`Self::tick_at`].
    fn tick(&self) {
        self.tick_at(std::time::Instant::now());
    }

    fn tick_at(&self, now: std::time::Instant) {
        self.done.set(self.done.get() + 1);
        let due = self
            .last_write
            .get()
            .is_none_or(|t| now.duration_since(t) >= std::time::Duration::from_secs(1));
        if due {
            self.render_progress(now);
        }
    }

    fn render_progress(&self, now: std::time::Instant) {
        self.last_write.set(Some(now));
        let state = if self.total.get() == 0 {
            LoadingState::Preparing
        } else {
            LoadingState::Building {
                done: self.done.get(),
                total: self.total.get(),
            }
        };
        self.write(render_loading_page(&self.label, state));
    }

    /// Build succeeded — redirect the browser to the finished page.
    fn finish_ok(&self) {
        self.write(render_loading_page(
            &self.label,
            LoadingState::Done {
                url: &self.target_rel,
            },
        ));
    }

    /// Build failed / target never produced — show the error, stop the loop.
    fn finish_err(&self, message: &str) {
        self.write(render_loading_page(
            &self.label,
            LoadingState::Error { message },
        ));
    }

    /// Atomic write (temp + rename) so a concurrent meta-refresh can't read a
    /// half-written page. Creates the html dir first: on a first-ever
    /// `clank html open` it doesn't exist yet (build_site makes it, but the
    /// loading page is written BEFORE the build), and without this the very
    /// first loading page would silently fail to write and the browser would
    /// open a 404 (codex 825cb42).
    fn write(&self, html: String) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = self.path.with_extension("html.tmp");
        if std::fs::write(&tmp, html).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

// ─────────────────────────── data ───────────────────────────

struct Review {
    author: String,
    verdict: Verdict,
    summary: String,
    body: String,
}

fn event_sha(e: &LogEvent) -> &CommitSha {
    match e {
        LogEvent::PlanIntro { sha, .. }
        | LogEvent::PlanCommit { sha, .. }
        | LogEvent::PlanFinalized { sha, .. }
        | LogEvent::PlanDeleted { sha, .. }
        | LogEvent::AdHoc { sha, .. } => sha,
    }
}

fn event_plan(e: &LogEvent) -> Option<&str> {
    match e {
        LogEvent::PlanIntro { plan, .. }
        | LogEvent::PlanCommit { plan, .. }
        | LogEvent::PlanFinalized { plan, .. }
        | LogEvent::PlanDeleted { plan, .. } => Some(plan.as_str()),
        LogEvent::AdHoc { .. } => None,
    }
}

fn event_kind_label(e: &LogEvent) -> &'static str {
    match e {
        LogEvent::PlanIntro { .. } => "intro",
        LogEvent::PlanCommit {
            touched_plan,
            touched_code,
            ..
        } => match (touched_plan, touched_code) {
            (true, false) => "plan",
            (false, true) => "code",
            (true, true) => "mixed",
            (false, false) => "commit",
        },
        LogEvent::PlanFinalized { .. } => "finish",
        LogEvent::PlanDeleted { .. } => "delete",
        LogEvent::AdHoc { .. } => "ad-hoc",
    }
}

fn collect_reviews(repo: &Path, shas: &[CommitSha]) -> BTreeMap<String, Vec<Review>> {
    let mut out: BTreeMap<String, Vec<Review>> = BTreeMap::new();
    if shas.is_empty() {
        return out;
    }
    let Ok(fv) = crate::feedback_scan::scan_feedback(repo, shas) else {
        return out;
    };
    for cf in &fv.per_commit {
        for (author, entry) in &cf.entries {
            let (summary, body) = std::fs::read_to_string(repo.join(&entry.source_path))
                .ok()
                .map(|raw| {
                    let fb = FeedbackBody::parse(&raw);
                    (fb.summary(), fb.details())
                })
                .unwrap_or_default();
            out.entry(cf.sha.as_str().to_string())
                .or_default()
                .push(Review {
                    author: author.as_str().to_string(),
                    verdict: entry.verdict,
                    summary,
                    body,
                });
        }
    }
    out
}

// ─────────────────────────── index ──────────────────────────

/// What of the status the index shows, and all that the renderer can
/// see of it: names, the head, the plan's gate and the open questions.
/// A snapshot's configured sources, agent settings and team resolution
/// never reach the page because they are not here.
struct IndexHeader<'a> {
    basename: &'a str,
    branch: Option<&'a str>,
    head_sha: Option<&'a str>,
    dirty: bool,
    active_plan: Option<&'a PlanWorkState>,
    last_finished: Option<&'a clank_core::repo_state::FinishedPlan>,
    blocks: &'a [crate::cli::block::BlockEntry],
}

impl<'a> IndexHeader<'a> {
    fn of(status: &'a StatusSnapshot) -> Self {
        Self {
            basename: &status.basename,
            branch: status.branch.as_deref(),
            head_sha: status.head_sha.as_deref(),
            dirty: status.dirty.is_some(),
            active_plan: status.active_plan.as_ref(),
            last_finished: status.last_finished.as_ref(),
            blocks: &status.blocks,
        }
    }
}

fn render_index(
    status: &IndexHeader<'_>,
    stash: &[(String, crate::cli::stash::StashRecord)],
    queue: &[crate::cli::queue::QueueEntry],
    events: &[LogEvent],
    reviews: &BTreeMap<String, Vec<Review>>,
    subjects: &BTreeMap<String, String>,
    head_sha: Option<&str>,
) -> String {
    let mut out = String::new();
    let meta = format!(
        "<meta name=\"clank:builder-version\" content=\"{BUILDER_VERSION}\">\n\
         <meta name=\"clank:last-built-sha\" content=\"{}\">\n",
        head_sha.unwrap_or("")
    );
    write_doc_open_with_meta(
        &mut out,
        &format!("clank · {}", status.basename),
        ".",
        &meta,
    );
    out.push_str("<header class=\"status\">\n");
    out.push_str(&format!("  <h1>{}</h1>\n", esc(status.basename)));
    let branch = status.branch.unwrap_or("(detached)");
    let head_short = status.head_sha.map(short).unwrap_or("(no head)");
    let dirty = if status.dirty { " · dirty" } else { "" };
    out.push_str(&format!(
        "  <div class=\"status-meta\"><span class=\"branch\">{}</span> · <code>{}</code>{}</div>\n",
        esc(branch),
        esc(head_short),
        dirty
    ));
    if let Some(p) = status.active_plan {
        out.push_str("  <ul class=\"plan-list\">\n");
        out.push_str(&format!(
                "    <li><span class=\"plan-pill\">{}</span> <span class=\"gate gate-{}\">{}</span> <span class=\"waiting\">{:?}</span></li>\n",
                esc(p.plan.as_str()),
                p.gate.as_str(),
                esc(p.gate.as_str()),
                p.waiting_on
            ));
        out.push_str("  </ul>\n");
    } else if let Some(fp) = status.last_finished {
        out.push_str(&format!(
            "  <div class=\"last-finished\">last finished: <span class=\"plan-pill\">{}</span> at <code>{}</code> · duration {}</div>\n",
            esc(fp.plan.as_str()),
            esc(short(fp.finalized_at.as_str())),
            crate::age::duration(fp.duration_secs)
        ));
    } else {
        out.push_str("  <div class=\"empty\">No active plans — repo is idle.</div>\n");
    }
    // STASH block — above the queue: stashed plans have COMMITS, making
    // them nearer to live work than queued ideas. Each links to its page;
    // omitted entirely when empty.
    if !stash.is_empty() {
        out.push_str("  <div class=\"stash\">stash:\n    <ul>\n");
        for (stem, record) in stash {
            let note = match &record.waiting_for {
                Some(w) => format!(" · waiting on {}", esc(w)),
                None => String::new(),
            };
            out.push_str(&format!(
                "      <li><a class=\"plan-pill\" href=\"stash/{stem}.html\">{stem}</a> <code>{n} commit(s)</code>{note}</li>\n",
                stem = esc(stem),
                n = record.shas.len(),
            ));
        }
        out.push_str("    </ul>\n  </div>\n");
    }
    // QUEUE block — the queued plans by priority, each linking to its
    // page. Omitted entirely when the queue is empty (no empty header).
    if !queue.is_empty() {
        out.push_str("  <div class=\"queue\">queue:\n    <ul>\n");
        for e in queue {
            out.push_str(&format!(
                "      <li><a class=\"plan-pill\" href=\"queue/{stem}.html\">{name}</a> <code>{prio:03}</code></li>\n",
                stem = esc(&e.file_stem()),
                name = esc(&e.name),
                prio = e.priority,
            ));
        }
        out.push_str("    </ul>\n  </div>\n");
    }
    if !status.blocks.is_empty() {
        out.push_str("  <div class=\"blocks\">blocks:\n    <ul>\n");
        for b in status.blocks {
            out.push_str(&format!(
                "      <li><code>{}</code> — {}</li>\n",
                esc(&b.name),
                esc(&b.question)
            ));
        }
        out.push_str("    </ul>\n  </div>\n");
    }
    out.push_str("</header>\n");

    out.push_str("<main>\n");
    out.push_str("<h2>Timeline</h2>\n");
    out.push_str(&render_timeline(
        events,
        reviews,
        subjects,
        PlanLinkMode::LinkRelativeToIndex,
        "",
    ));
    out.push_str("</main>\n");
    write_doc_close(&mut out);
    out
}

/// How umbrella plan-pills link out.
#[derive(Copy, Clone)]
enum PlanLinkMode {
    /// `<a class="plan-pill" href="plan/<stem>.html">…</a>`
    /// — used on the index page.
    LinkRelativeToIndex,
    /// Plain `<span class="plan-pill">` — used on a plan page
    /// itself (self-link is noise).
    NoLink,
}

/// Render the `<div class="timeline">` block: newest-first
/// umbrella sections grouping contiguous same-plan events.
/// Returns the full block (or an empty-state paragraph when
/// there are no events).
///
/// `commit_href_prefix` makes per-row commit links resolve
/// correctly from non-root pages: `""` from the index,
/// `"../"` from `.clank/html/plan/<stem>.html`.
fn render_timeline(
    events: &[LogEvent],
    reviews: &BTreeMap<String, Vec<Review>>,
    subjects: &BTreeMap<String, String>,
    plan_link_mode: PlanLinkMode,
    commit_href_prefix: &str,
) -> String {
    if events.is_empty() {
        return "<p class=\"empty\">No events yet.</p>\n".to_string();
    }
    let mut out = String::from("<div class=\"timeline\">\n");
    // Group newest-first via the SHARED contiguous-run rule.
    let newest_first: Vec<&LogEvent> = events.iter().rev().collect();
    for (key, run) in clank_core::repo_state::umbrella_sections(&newest_first, true) {
        out.push_str(&render_umbrella(
            &key,
            &run,
            reviews,
            subjects,
            plan_link_mode,
            commit_href_prefix,
        ));
    }
    out.push_str("</div>\n");
    out
}

/// One umbrella section: header + the rows it groups, in
/// newest-first order (the caller already ordered the run).
fn render_umbrella(
    key: &UmbrellaKey,
    rows: &[&LogEvent],
    reviews: &BTreeMap<String, Vec<Review>>,
    subjects: &BTreeMap<String, String>,
    plan_link_mode: PlanLinkMode,
    commit_href_prefix: &str,
) -> String {
    let mut out = format!(
        "<section class=\"umbrella umbrella-{kind}\" data-umbrella-key=\"{key_attr}\">\n",
        kind = umbrella_kind_class(key),
        key_attr = esc(&umbrella_attr_value(key))
    );
    out.push_str("  <header class=\"umbrella-header\">");
    match key {
        UmbrellaKey::Plan(p) => match plan_link_mode {
            PlanLinkMode::LinkRelativeToIndex => out.push_str(&format!(
                "<a class=\"plan-pill\" href=\"plan/{}.html\">{}</a>",
                esc(p.as_str()),
                esc(p.as_str())
            )),
            PlanLinkMode::NoLink => out.push_str(&format!(
                "<span class=\"plan-pill\">{}</span>",
                esc(p.as_str())
            )),
        },
        UmbrellaKey::AdHoc => out.push_str("<span class=\"adhoc-label\">ad-hoc</span>"),
    }
    if let Some(duration) = rows.iter().find_map(|e| match e {
        LogEvent::PlanFinalized { duration_secs, .. } => Some(*duration_secs),
        _ => None,
    }) {
        out.push_str(&format!(
            " <span class=\"duration\">· {}</span>",
            crate::age::duration(duration)
        ));
    }
    out.push_str("</header>\n");
    for event in rows {
        out.push_str(&render_row(event, reviews, subjects, commit_href_prefix));
    }
    out.push_str("</section>\n");
    out
}

/// One timeline row. Tagged with `data-sha=<full-sha>` so the
/// incremental splicer can target it by selector.
fn render_row(
    event: &LogEvent,
    reviews: &BTreeMap<String, Vec<Review>>,
    subjects: &BTreeMap<String, String>,
    commit_href_prefix: &str,
) -> String {
    let sha = event_sha(event);
    let kind = event_kind_label(event);
    let marks = reviews
        .get(sha.as_str())
        .map(|v| verdict_marks_html(v.as_slice()))
        .unwrap_or_default();
    let raw_subject = subjects.get(sha.as_str()).map(String::as_str).unwrap_or("");
    let body = clank_core::repo_state::parse_subject(raw_subject).body;
    let mut out = format!("<div class=\"row\" data-sha=\"{}\">\n", esc(sha.as_str()));
    out.push_str(&format!(
        "  <button class=\"sha-copy\" type=\"button\" data-sha=\"{full}\" title=\"{full}\">{short}</button>\n",
        full = esc(sha.as_str()),
        short = esc(short(sha.as_str()))
    ));
    out.push_str(&format!(
        "  <a class=\"row-link\" href=\"{}commit/{}.html\">\n",
        commit_href_prefix,
        esc(sha.as_str())
    ));
    out.push_str(&format!(
        "    <span class=\"kind kind-{}\">{}</span>\n",
        kind, kind
    ));
    out.push_str(&format!(
        "    <span class=\"subject\">{}</span>\n",
        esc(body.trim())
    ));
    out.push_str(&format!("    <span class=\"marks\">{marks}</span>\n"));
    let iso = fmt_ts(event.ts());
    out.push_str(&format!(
        "    <time class=\"ts\" data-iso=\"{iso}\">{iso}</time>\n",
        iso = esc(&iso)
    ));
    out.push_str("  </a>\n");
    out.push_str("</div>\n");
    out
}

// Display adapters over the SHARED umbrella key (core owns the
// grouping rule — log-plan-umbrellas factored it so html and the
// oneline renderers can't drift on "what counts as one umbrella").
use clank_core::repo_state::UmbrellaKey;

fn umbrella_kind_class(key: &UmbrellaKey) -> &'static str {
    match key {
        UmbrellaKey::Plan(_) => "plan",
        UmbrellaKey::AdHoc => "adhoc",
    }
}

fn umbrella_attr_value(key: &UmbrellaKey) -> String {
    match key {
        UmbrellaKey::Plan(p) => p.as_str().to_string(),
        UmbrellaKey::AdHoc => "ad-hoc".to_string(),
    }
}

// ──────────────────────── commit page ───────────────────────

fn render_commit_page(
    repo: &Path,
    event: &LogEvent,
    reviews: &BTreeMap<String, Vec<Review>>,
) -> String {
    let sha = event_sha(event);
    let empty: Vec<Review> = Vec::new();
    let reviews_here = reviews.get(sha.as_str()).unwrap_or(&empty);
    // A plan-only commit is read for its plan, so the plan is the
    // centrepiece and the diff folded; any other commit the reverse.
    let plan_is_centerpiece = matches!(
        event,
        LogEvent::PlanIntro { .. }
            | LogEvent::PlanFinalized { .. }
            | LogEvent::PlanCommit {
                touched_plan: true,
                touched_code: false,
                ..
            }
    );
    let plan_md = plan_is_centerpiece
        .then(|| plan_body_at_commit(repo, event))
        .flatten();
    render_commit_doc(
        repo,
        sha,
        event_plan(event),
        event_kind_label(event),
        plan_md.as_deref(),
        reviews_here,
    )
}

/// The page for a commit the fold knows nothing of — history from
/// before adoption, which the site never builds because its events
/// begin at adoption. Rendered on request from git alone: no plan,
/// no reviews, the diff open (codex on b1c0cf8).
pub(crate) fn render_history_commit_page(repo: &Path, sha: &CommitSha) -> String {
    render_commit_doc(repo, sha, None, "history", None, &[])
}

/// One commit's page from its parts: `plan_md` present means the
/// plan is the centrepiece and the diff is folded.
fn render_commit_doc(
    repo: &Path,
    sha: &CommitSha,
    plan: Option<&str>,
    kind: &str,
    plan_md: Option<&str>,
    reviews_here: &[Review],
) -> String {
    let subject = commit_subject(repo, sha);
    let plan_is_centerpiece = plan_md.is_some();

    let mut out = String::new();
    write_doc_open(
        &mut out,
        &format!("commit {} · clank", short(sha.as_str())),
        "..",
    );
    out.push_str("<header class=\"commit-header\">\n");
    out.push_str("  <p class=\"crumb\"><a href=\"../index.html\">← timeline</a></p>\n");
    out.push_str(&format!(
        "  <h1><button class=\"sha-copy\" type=\"button\" data-sha=\"{full}\" title=\"{full}\">{short}</button> <span class=\"kind kind-{}\">{}</span></h1>\n",
        kind,
        kind,
        full = esc(sha.as_str()),
        short = esc(short(sha.as_str()))
    ));
    if let Some(p) = plan {
        out.push_str(&format!(
            "  <div class=\"plan-line\">plan: <a class=\"plan-pill\" href=\"../plan/{}.html\">{}</a></div>\n",
            esc(p),
            esc(p)
        ));
    }
    let subject_body = clank_core::repo_state::parse_subject(&subject).body;
    out.push_str(&format!(
        "  <h2 class=\"subject\">{}</h2>\n",
        esc(subject_body)
    ));
    let body = commit_body(repo, sha);
    if !body.is_empty() {
        out.push_str(&format!(
            "  <pre class=\"commit-body\">{}</pre>\n",
            esc(&body)
        ));
    }
    out.push_str(&format!(
        "  <p class=\"sha-full\"><button class=\"sha-copy\" type=\"button\" data-sha=\"{full}\" title=\"{full}\">{full}</button></p>\n",
        full = esc(sha.as_str())
    ));
    out.push_str("</header>\n");

    out.push_str("<main>\n");
    if let Some(md) = plan_md {
        out.push_str("<section class=\"plan-body\">\n");
        out.push_str("  <h3>Plan at this commit</h3>\n");
        out.push_str("  <article class=\"md\">\n");
        out.push_str(&render_markdown(md));
        out.push_str("  </article>\n");
        out.push_str("</section>\n");
    }

    // Feedback.
    out.push_str("<section class=\"feedback\">\n");
    out.push_str("  <h3>Reviews</h3>\n");
    if reviews_here.is_empty() {
        out.push_str("  <p class=\"empty\">No reviewer has weighed in.</p>\n");
    } else {
        for r in reviews_here {
            out.push_str(&format!(
                "  <article class=\"review verdict-{}\">\n",
                verdict_slug(r.verdict)
            ));
            out.push_str(&format!(
                "    <header><strong>{}</strong> <span class=\"verdict\">{}</span></header>\n",
                esc(&r.author),
                verdict_label(r.verdict)
            ));
            if !r.summary.is_empty() {
                out.push_str(&format!(
                    "    <p class=\"summary\">{}</p>\n",
                    esc(&r.summary)
                ));
            }
            if !r.body.is_empty() {
                out.push_str("    <div class=\"md\">\n");
                out.push_str(&render_markdown(&r.body));
                out.push_str("    </div>\n");
            }
            out.push_str("  </article>\n");
        }
    }
    out.push_str("</section>\n");

    // Diff.
    // Metadata first: status and counts for every path, bounded by
    // the FILE COUNT. Only what will be shown is then fetched, one
    // file at a time, through a reader that stops at its budget — so
    // a commit that deleted a hundred megabytes is never read, let
    // alone rendered.
    let changed = crate::git_io::commit_changed_paths(repo, sha.as_str()).unwrap_or_default();
    out.push_str("<section class=\"diff\">\n");
    out.push_str(&format!(
        "  <details{}><summary>Diff ({} file{})</summary>\n",
        if plan_is_centerpiece { "" } else { " open" },
        changed.len(),
        if changed.len() == 1 { "" } else { "s" }
    ));
    if changed.is_empty() {
        out.push_str("  <p class=\"empty\">No file changes.</p>\n");
    } else {
        out.push_str(&render_changed_files(repo, sha, &changed));
    }
    out.push_str("  </details>\n");
    out.push_str("</section>\n");
    out.push_str("</main>\n");
    write_doc_close(&mut out);
    out
}

// ───────────────────────── plan page ────────────────────────

/// Lifecycle slot of a plan as inferred from its events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanLifecycle {
    Active,
    Finished,
}

/// Walk `events` and group plan-tagged ones by stem along
/// with the lifecycle implied by the latest plan-touching
/// event. Plans whose latest event is `PlanDeleted` are
/// excluded.
fn collect_plan_buckets(events: &[LogEvent]) -> BTreeMap<String, PlanLifecycle> {
    let mut latest: BTreeMap<String, &LogEvent> = BTreeMap::new();
    for e in events {
        if let Some(stem) = event_plan(e) {
            // Last write wins → latest event per stem.
            latest.insert(stem.to_string(), e);
        }
    }
    let mut out = BTreeMap::new();
    for (stem, e) in latest {
        match e {
            LogEvent::PlanDeleted { .. } => continue,
            LogEvent::PlanFinalized { .. } => {
                out.insert(stem, PlanLifecycle::Finished);
            }
            _ => {
                out.insert(stem, PlanLifecycle::Active);
            }
        }
    }
    out
}

/// `git show HEAD:<.clank/{plans,finished}/<stem>.md>` —
/// empty `None` if either git or the path resolves
/// unsuccessfully.
fn plan_body_at_head(repo: &Path, stem: &str, lifecycle: PlanLifecycle) -> Option<String> {
    let head = head_sha(repo).ok().flatten()?;
    let path = match lifecycle {
        PlanLifecycle::Active => crate::init_facts::plan_md_rel(stem),
        PlanLifecycle::Finished => crate::init_facts::finished_md_rel(stem),
    };
    crate::git_io::show_blob(repo, &head, std::path::Path::new(&path)).ok()
}

/// A queued plan's page: the draft body as markdown under a header naming
/// the queue position. Mirrors the plan page's shape so queued and active
/// plans read consistently; no timeline (a queued plan has no commits yet).
fn render_queue_page(name: &str, priority: u16, body: &str) -> String {
    let mut out = String::new();
    write_doc_open(&mut out, &format!("queued {name} · clank"), "..");
    out.push_str("<header class=\"plan-header\">\n");
    out.push_str("  <p class=\"crumb\"><a href=\"../index.html\">← timeline</a></p>\n");
    out.push_str(&format!(
        "  <h1><span class=\"plan-pill\">{}</span></h1>\n",
        esc(name)
    ));
    out.push_str(&format!(
        "  <div class=\"plan-state\">queued · priority {priority:03}</div>\n"
    ));
    out.push_str("</header>\n");
    out.push_str("<main>\n");
    out.push_str("<section class=\"plan-body\">\n");
    out.push_str("  <article class=\"md\">\n");
    out.push_str(&render_markdown(body));
    out.push_str("  </article>\n");
    out.push_str("</section>\n");
    out.push_str("</main>\n");
    write_doc_close(&mut out);
    out
}

/// A stashed plan's page: name + commit list (inline — the commits are
/// off the branch, so no commit pages exist to link) + the plan body
/// read from the record's protective ref.
fn render_stash_page(
    name: &str,
    waiting_for: Option<&str>,
    commits: &[(String, String)],
    body: &str,
) -> String {
    let mut out = String::new();
    write_doc_open(&mut out, &format!("stashed {name} · clank"), "..");
    out.push_str("<header class=\"plan-header\">\n");
    out.push_str("  <p class=\"crumb\"><a href=\"../index.html\">← timeline</a></p>\n");
    out.push_str(&format!(
        "  <h1><span class=\"plan-pill\">{}</span></h1>\n",
        esc(name)
    ));
    let state_line = match waiting_for {
        Some(w) => format!(
            "stashed · {} commit(s) · waiting on {}",
            commits.len(),
            esc(w)
        ),
        None => format!("stashed · {} commit(s)", commits.len()),
    };
    out.push_str(&format!("  <div class=\"plan-state\">{state_line}</div>\n"));
    out.push_str("</header>\n");
    out.push_str("<main>\n");
    out.push_str("<h2>Stashed commits</h2>\n<ul>\n");
    for (short, subject) in commits {
        out.push_str(&format!(
            "  <li><code>{}</code> {}</li>\n",
            esc(short),
            esc(subject)
        ));
    }
    out.push_str("</ul>\n");
    if !body.is_empty() {
        out.push_str("<section class=\"plan-body\">\n  <article class=\"md\">\n");
        out.push_str(&render_markdown(body));
        out.push_str("  </article>\n</section>\n");
    }
    out.push_str("</main>\n");
    write_doc_close(&mut out);
    out
}

fn render_plan_page(
    repo: &Path,
    stem: &str,
    lifecycle: PlanLifecycle,
    plan_events: &[LogEvent],
    reviews: &BTreeMap<String, Vec<Review>>,
    subjects: &BTreeMap<String, String>,
    work: Option<&PlanWorkState>,
) -> String {
    let mut out = String::new();
    write_doc_open(&mut out, &format!("plan {stem} · clank"), "..");
    out.push_str("<header class=\"plan-header\">\n");
    out.push_str("  <p class=\"crumb\"><a href=\"../index.html\">← timeline</a></p>\n");
    out.push_str(&format!(
        "  <h1><span class=\"plan-pill\">{}</span></h1>\n",
        esc(stem)
    ));
    let state_line = match lifecycle {
        PlanLifecycle::Active => {
            let mut bits = vec!["active".to_string()];
            if let Some(w) = work {
                bits.push(format!("gate: {}", verdict_gate_label(w.gate)));
                let waiting = waiting_on_label(&w.waiting_on);
                if !waiting.is_empty() {
                    bits.push(format!("waiting on {waiting}"));
                }
            }
            bits.join(" · ")
        }
        PlanLifecycle::Finished => match plan_events.iter().rev().find_map(|e| match e {
            LogEvent::PlanFinalized { duration_secs, .. } => Some(*duration_secs),
            _ => None,
        }) {
            Some(duration) => format!("finished · duration {}", crate::age::duration(duration)),
            None => "finished".to_string(),
        },
    };
    out.push_str(&format!(
        "  <div class=\"plan-state\">{}</div>\n",
        esc(&state_line)
    ));
    out.push_str("</header>\n");

    out.push_str("<main>\n");
    out.push_str("<h2>Timeline</h2>\n");
    out.push_str(&render_timeline(
        plan_events,
        reviews,
        subjects,
        PlanLinkMode::NoLink,
        "../",
    ));

    if let Some(md) = plan_body_at_head(repo, stem, lifecycle) {
        out.push_str("<section class=\"plan-body\">\n");
        out.push_str("  <h3>Plan (latest revision)</h3>\n");
        out.push_str("  <article class=\"md\">\n");
        out.push_str(&render_markdown(&md));
        out.push_str("  </article>\n");
        out.push_str("</section>\n");
    }

    out.push_str("</main>\n");
    write_doc_close(&mut out);
    out
}

fn verdict_gate_label(g: clank_core::vocab::CommitGateState) -> &'static str {
    use clank_core::vocab::CommitGateState as G;
    match g {
        G::Continued => "continued",
        G::Finished => "finished",
        G::ChangesRequested => "changes-requested",
        G::Unreviewed => "unreviewed",
        G::Blocked => "blocked",
        G::ContinuedPendingGate => "continued-pending-gate",
    }
}

fn waiting_on_label(w: &clank_core::plan_view::WaitingOn) -> String {
    use clank_core::plan_view::WaitingOn as W;
    match w {
        W::Blocked { .. } => "blocked (human)".to_string(),
        W::ReviewerApprovalsMissing { missing } => {
            let mut names: Vec<String> = missing
                .as_slice()
                .iter()
                .map(|a| a.as_str().to_string())
                .collect();
            names.sort();
            format!("reviewers ({})", names.join(", "))
        }
        W::GateReviewersMissing { missing } => {
            let mut names: Vec<String> = missing
                .as_slice()
                .iter()
                .map(|a| a.as_str().to_string())
                .collect();
            names.sort();
            format!("gate reviewers ({})", names.join(", "))
        }
        W::MasterToRevise { .. } => "master to revise".to_string(),
        W::MasterToContinue => "master to continue".to_string(),
        W::MasterToFinalize => "master to finalize".to_string(),
        W::MasterToCommit => "master to commit".to_string(),
        W::MasterToFixCommitTag => "master to fix commit tag".to_string(),
    }
}

// ─────────────────────────── diff ───────────────────────────

/// One file's hunks. The PATH is deliberately not here: it comes
/// from `--raw`, which spells it exactly, while a `diff --git` line
/// quotes and prefixes it.
struct FilePatch {
    hunks: Vec<Hunk>,
}

struct Hunk {
    /// Verbatim hunk header line including `@@ ... @@`.
    header_line: String,
    /// Starting old/new line numbers from `@@ -A,B +C,D @@`.
    old_start: u32,
    new_start: u32,
    /// Body lines (without trailing `\n`).
    body: Vec<String>,
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32)> {
    // `@@ -A,B +C,D @@ optional context`
    let stripped = line.strip_prefix("@@ ")?;
    let close = stripped.find("@@")?;
    let nums = &stripped[..close];
    let mut parts = nums.split_whitespace();
    let old_chunk = parts.next()?.strip_prefix('-')?;
    let new_chunk = parts.next()?.strip_prefix('+')?;
    let old_start: u32 = old_chunk.split(',').next()?.parse().ok()?;
    let new_start: u32 = new_chunk.split(',').next()?.parse().ok()?;
    Some((old_start, new_start))
}

/// The most bytes a whole commit page's diff may reach, closing
/// markup and tally included. Nothing on the page exceeds this.
///
/// Rendered, not source: counting source bytes would let a page
/// expand its way past the ceiling on the way out.
const PAGE_BYTE_BUDGET: usize = 4 * 1024 * 1024;

/// Bytes of the ceiling held back so that whatever is open can always
/// be closed and the tally can always be written.
///
/// Covers one open hunk and file close, one cut notice, and the
/// closing `N further file(s) omitted`. The notice is what makes this
/// a constant: past [`NOTE_PATH_MAX`] it drops the recovery command
/// rather than growing with the path.
const TAIL_RESERVE: usize = 1024;

/// The longest path the cut notice will spell a command for.
const NOTE_PATH_MAX: usize = 200;

/// Bytes held back from the patches for the named rows: enough for
/// the capped number of ordinary ones.
///
/// A page whose patches filled the ceiling should still NAME the files
/// it could not show: a name is the cheap half and often the useful
/// one. Without a reserve the first oversized patch would swallow the
/// whole list into the tally. It is not a licence to overspend —
/// unusually long paths exhaust it and are tallied like anything
/// else.
const SUMMARY_RESERVE: usize = SUMMARY_ROW_CAP * 160;

/// The most bytes of one file's patch ever READ from git.
///
/// Purely an acquisition bound — how much is held in memory at once,
/// and so how much of a huge patch can possibly be shown. It does NOT
/// bound the page: the rendered size of a patch cannot be predicted
/// from its source size (a file of blank lines costs two source bytes
/// a line and about two hundred rendered), so the page enforces its
/// own ceiling per element instead of trusting a ratio.
const FILE_BYTE_BUDGET: usize = 256 * 1024;

/// The most summary rows to name once the budget is spent. 39,000
/// filenames is also a page nobody can open.
const SUMMARY_ROW_CAP: usize = 200;

/// The most files one page will ATTEMPT to fetch.
///
/// The byte ceiling bounds what a page contains, not what building it
/// costs: every file is read before the ceiling can stop it. Measured
/// on a 48,199-path commit whose patches average 1.1 KB, the ceiling
/// fills at ~628 files, and a fetch costs ~5.5 ms warm or ~98 ms cold
/// — the first read of that blob from disk. That is ~60 s for one
/// page, cold, rebuilt per snapshot.
///
/// Fetching fewer files is the only lever that helps. Two others were
/// measured and rejected: acquiring by the blob shas `--raw` already
/// carries is 5.1 ms against 5.6 ms for the pathspec form and would
/// put patch identity back on a sha pair instead of the stated path;
/// and batching, while a bare `git` spawn is 3.5 ms of the warm cost,
/// does nothing for the cold case that actually hurts.
///
/// 50 keeps the fetch phase to roughly five seconds on that workload
/// — an estimate from it, not a deadline; no git read here has one.
/// Commits above 50 files were going to be truncated by the byte
/// ceiling anyway.
const FETCH_CAP: usize = 50;

/// What became of one file's patch on the page.
#[derive(Debug, PartialEq, Eq)]
enum Placed {
    /// Every hunk fit.
    Whole,
    /// The prefix that fit is shown; the page is full.
    Cut,
    /// Not even the heading fit — name it instead.
    Nothing,
}

/// A commit page's diff under construction, and the ceiling it spends.
///
/// Every changed path lands here exactly once: as a patch, as a named
/// row, or — once neither fits — as one more in the tally. Bytes are
/// counted as RENDERED, because that is what reaches the disk, and
/// they are counted at every append: a budget checked once per file
/// is not a budget.
#[derive(Default)]
struct DiffPage {
    out: String,
    spent: usize,
    named: usize,
    unnamed: usize,
}

impl DiffPage {
    /// Bytes a named row may still spend: everything but the tail.
    fn room_for_row(&self) -> usize {
        PAGE_BYTE_BUDGET
            .saturating_sub(TAIL_RESERVE)
            .saturating_sub(self.spent)
    }

    /// Bytes a patch may still spend: the rows' reserve is not its to
    /// take.
    fn room_for_patch(&self) -> usize {
        self.room_for_row().saturating_sub(SUMMARY_RESERVE)
    }

    /// Append a patch element only if the whole of it fits. Half an
    /// element is not an element, so this is the only way patch
    /// content goes on the page.
    fn try_push(&mut self, s: &str) -> bool {
        if s.len() > self.room_for_patch() {
            return false;
        }
        self.spent += s.len();
        self.out.push_str(s);
        true
    }

    /// Closing markup, a cut notice, the tally: spends the reserve and
    /// is never refused, which is what the reserve is for.
    fn push_tail(&mut self, s: &str) {
        self.spent += s.len();
        self.out.push_str(s);
    }

    fn name(&mut self, c: &crate::git_io::ChangedPath) {
        if self.named >= SUMMARY_ROW_CAP {
            self.unnamed += 1;
            return;
        }
        let row = render_changed_summary(c);
        if row.len() > self.room_for_row() {
            self.unnamed += 1;
            return;
        }
        self.spent += row.len();
        self.out.push_str(&row);
        self.named += 1;
    }

    /// One file's patch, element by element, stopping when the page
    /// is full rather than deciding up front whether it will fit.
    fn push_file(&mut self, fp: &FilePatch, path: &str) -> Placed {
        if !self.try_push(&format!(
            "  <details open class=\"file\"><summary>{}</summary>\n",
            esc(path)
        )) {
            return Placed::Nothing;
        }
        let ext = std::path::Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_string());
        let mut hunk_open = false;
        let mut cut = false;
        for hunk in &fp.hunks {
            if !self.try_push("    <div class=\"hunk\">\n") {
                cut = true;
                break;
            }
            hunk_open = true;
            if !self.try_push(&format!(
                "      <div class=\"line hunk-hdr\"><span class=\"src\">{}</span></div>\n",
                esc(&hunk.header_line)
            )) {
                cut = true;
                break;
            }
            let mut old_no = hunk.old_start;
            let mut new_no = hunk.new_start;
            for line in &hunk.body {
                let row = render_diff_line(line, ext.as_deref(), &mut old_no, &mut new_no);
                if !self.try_push(&row) {
                    cut = true;
                    break;
                }
            }
            if cut || !self.try_push("    </div>\n") {
                cut = true;
                break;
            }
            hunk_open = false;
        }
        if hunk_open {
            self.push_tail("    </div>\n");
        }
        self.push_tail("  </details>\n");
        if cut { Placed::Cut } else { Placed::Whole }
    }

    fn finish(mut self) -> String {
        if self.unnamed > 0 {
            self.push_tail(&format!(
                "  <p class=\"omitted\">{} further file(s) omitted.</p>\n",
                self.unnamed
            ));
        }
        self.out
    }
}

/// Every changed path, as much of it as the ceiling allows.
///
/// A deletion and a binary change are never fetched: their bodies are
/// exactly what filled 166 GB, and the row already carries what there
/// is to say. Everything else is fetched per file and rendered into
/// the page until the page is full.
fn render_changed_files(
    repo: &Path,
    sha: &CommitSha,
    changed: &[crate::git_io::ChangedPath],
) -> String {
    render_changed_files_with(sha, changed, |path| {
        crate::git_io::file_patch_text(repo, sha.as_str(), path, FILE_BYTE_BUDGET).ok()
    })
}

/// The rendering, with acquisition passed in.
///
/// Injected because the thing to prove about the fetch cap is work
/// NOT DONE, which no assertion on the output can see: a fetch that
/// errored or came back empty leaves nothing on the page and still
/// cost its subprocess.
fn render_changed_files_with(
    sha: &CommitSha,
    changed: &[crate::git_io::ChangedPath],
    mut fetch: impl FnMut(&str) -> Option<crate::git_io::BoundedOutput>,
) -> String {
    let mut page = DiffPage::default();
    let mut full = false;
    let mut attempted = 0usize;
    for c in changed {
        // Never fetched — a deletion's former content and a binary's
        // bytes are not diffs anyone reads. Costing nothing, these
        // spend none of the fetch budget either, and neither do the
        // files reached after the page filled up.
        if full || c.is_delete() || c.is_binary() {
            page.name(c);
            continue;
        }
        if attempted >= FETCH_CAP {
            page.name(c);
            continue;
        }
        // Counted before the attempt, not after a success: an error,
        // an empty result and an unparsable one each cost the same
        // subprocess as a patch that renders.
        attempted += 1;
        let Some(patch) = fetch(&c.path) else {
            page.name(c);
            continue;
        };
        let text = String::from_utf8_lossy(&patch.bytes).to_string();
        let files = parse_unified_diff(&text);
        // One literal path must bring back exactly one file. With
        // literal pathspecs nothing else can happen, so no test can
        // reach this branch — it is here because the alternative,
        // showing "the first one", is how a deleted file's body got
        // onto the page in the first place.
        let [fp] = &files[..] else {
            page.name(c);
            continue;
        };
        match page.push_file(fp, &c.path) {
            Placed::Nothing => page.name(c),
            Placed::Cut => {
                page.push_tail(&cut_notice(sha, &c.path, true));
                full = true;
            }
            Placed::Whole if patch.truncated => {
                let notice = cut_notice(sha, &c.path, false);
                if !page.try_push(&notice) {
                    page.push_tail(&notice);
                    full = true;
                }
            }
            Placed::Whole => {}
        }
    }
    page.finish()
}

/// A path as one shell word, spelled exactly.
///
/// Literal semantics come from `--literal-pathspecs` on the command,
/// which is the same mechanism the fetch itself uses. A `:(literal)`
/// prefix must NOT be added on top: the flag disables pathspec magic,
/// so the prefix would become part of the filename git looks for and
/// the command would find nothing (codex on 5096f03).
fn shell_word(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

/// Says the patch is cut and how to read the rest.
///
/// Past [`NOTE_PATH_MAX`] the command is dropped rather than spelled,
/// so the notice stays inside [`TAIL_RESERVE`] for any name git can
/// produce — a wrong command would be worse than none.
fn cut_notice(sha: &CommitSha, path: &str, page_full: bool) -> String {
    let why = if page_full {
        "The rest of this page is omitted".to_string()
    } else {
        format!("This patch is longer than {} KiB", FILE_BYTE_BUDGET / 1024)
    };
    if path.len() > NOTE_PATH_MAX {
        return format!("  <p class=\"omitted\">{}.</p>\n", esc(&why));
    }
    format!(
        "  <p class=\"omitted\">{} and is cut here. <code>git \
         --literal-pathspecs show {} -- {}</code> has the rest.</p>\n",
        esc(&why),
        esc(&sha.as_str()[..12.min(sha.as_str().len())]),
        esc(&shell_word(path)),
    )
}

/// What a file contributes to a page when its patch is not shown.
fn render_changed_summary(c: &crate::git_io::ChangedPath) -> String {
    use crate::git_io::Counts;
    let what = match (c.status, c.counts) {
        ('D', Counts::Binary) => "deleted, binary".to_string(),
        ('A', Counts::Binary) => "added, binary".to_string(),
        (_, Counts::Binary) => "binary, changed".to_string(),
        ('D', Counts::Lines(_, r)) => format!("deleted, {r} line(s)"),
        ('A', Counts::Lines(a, _)) => format!("added, {a} line(s)"),
        (_, Counts::Lines(a, r)) => format!("+{a} −{r}"),
        ('D', Counts::Unknown) => "deleted".to_string(),
        ('A', Counts::Unknown) => "added".to_string(),
        (_, Counts::Unknown) => "changed".to_string(),
    };
    format!(
        "  <div class=\"file named\"><span class=\"path\">{}</span> \
         <span class=\"what\">{}</span></div>\n",
        esc(&c.path),
        esc(&what),
    )
}

fn parse_unified_diff(text: &str) -> Vec<FilePatch> {
    let mut files: Vec<FilePatch> = Vec::new();
    let mut in_file = false;
    let mut cur_hunks: Vec<Hunk> = Vec::new();
    let mut cur_hunk: Option<Hunk> = None;
    for line in text.lines() {
        if line.starts_with("diff --git") {
            if let Some(h) = cur_hunk.take() {
                cur_hunks.push(h);
            }
            if in_file {
                files.push(FilePatch {
                    hunks: std::mem::take(&mut cur_hunks),
                });
            }
            in_file = true;
        } else if line.starts_with("@@") {
            if let Some(h) = cur_hunk.take() {
                cur_hunks.push(h);
            }
            let (old_start, new_start) = parse_hunk_header(line).unwrap_or((0, 0));
            cur_hunk = Some(Hunk {
                header_line: line.to_string(),
                old_start,
                new_start,
                body: Vec::new(),
            });
        } else if let Some(h) = cur_hunk.as_mut() {
            h.body.push(line.to_string());
        }
        // Anything else is pre-hunk metadata (index, ---, +++), which
        // only ever carried the path this no longer reads.
    }
    if let Some(h) = cur_hunk.take() {
        cur_hunks.push(h);
    }
    if in_file {
        files.push(FilePatch { hunks: cur_hunks });
    }
    files
}

/// One diff line as its own append unit, advancing the line numbers.
///
/// A unit, not a fragment: the page stops between whole rows, so a
/// budget can never leave an unclosed element behind.
fn render_diff_line(line: &str, ext: Option<&str>, old_no: &mut u32, new_no: &mut u32) -> String {
    let (cls, sign, source) = classify_line(line);
    let (old_label, new_label) = match cls {
        "add" => {
            let l = (String::new(), new_no.to_string());
            *new_no += 1;
            l
        }
        "del" => {
            let l = (old_no.to_string(), String::new());
            *old_no += 1;
            l
        }
        "ctx" => {
            let l = (old_no.to_string(), new_no.to_string());
            *old_no += 1;
            *new_no += 1;
            l
        }
        _ => (String::new(), String::new()),
    };
    let highlighted = if source.is_empty() {
        String::new()
    } else {
        crate::cli::html_highlight::highlight_line(ext, source)
    };
    format!(
        "      <div class=\"line {cls}\"><span class=\"ln old\">{}</span><span class=\"ln new\">{}</span><span class=\"sign\">{}</span><span class=\"src\">{}</span></div>\n",
        esc(&old_label),
        esc(&new_label),
        esc(sign),
        highlighted
    )
}

fn classify_line(line: &str) -> (&'static str, &'static str, &str) {
    // `parse_unified_diff` puts file-header lines (`+++ b/...`
    // and `--- a/...`) on FilePatch::header, not in any hunk
    // body. Inside a hunk body, the leading `+`/`-` is always
    // the diff sign — content that itself starts with `+`/`-`
    // (e.g. an added `++x` line lands as `+++x`) still has
    // the diff sign as its first byte. Classify on that byte
    // alone; never re-special-case multi-byte prefixes.
    if let Some(rest) = line.strip_prefix('+') {
        ("add", "+", rest)
    } else if let Some(rest) = line.strip_prefix('-') {
        ("del", "-", rest)
    } else if let Some(rest) = line.strip_prefix(' ') {
        ("ctx", " ", rest)
    } else if line.starts_with('\\') {
        // "\ No newline at end of file" — context annotation;
        // show verbatim with empty line numbers.
        ("meta", " ", line)
    } else {
        ("ctx", " ", line)
    }
}

// ─────────────────────────── helpers ────────────────────────

pub(crate) fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// The schemes a rendered destination may carry. A destination with
/// NO scheme — a relative path, a fragment — is fine too; it can only
/// point within the site that served it.
const SAFE_SCHEMES: &[&str] = &["http", "https", "mailto"];

/// Whether `dest` may become an `href`/`src`.
///
/// pulldown-cmark escapes a destination for the ATTRIBUTE it lands in
/// and says nothing about what it means, so `[x](javascript:…)` — with
/// no raw HTML anywhere — otherwise renders as an executable link
/// (codex on b83432b).
///
/// An allow-list needs no defence against obfuscation, which is the
/// point of writing it this way round: `java&#9;script:` and
/// `%6aavascript:` do not appear in the list either. Stripping
/// whitespace first, as this did, could only ever make MORE
/// destinations match — leniency wearing a safety coat, and a
/// mutation that removed it changed nothing.
pub(crate) fn safe_destination(dest: &str) -> bool {
    // A colon before any `/`, `?` or `#` is a scheme; after one of
    // those it is just a character in a path or query.
    let Some(colon) = dest.find(':') else {
        return true;
    };
    if dest[..colon].contains(['/', '?', '#']) {
        return true;
    }
    SAFE_SCHEMES.contains(&dest[..colon].to_ascii_lowercase().as_str())
}

pub(crate) fn render_markdown(md: &str) -> String {
    render_markdown_with(md, false)
}

/// [`render_markdown`] keeping every line break: a single newline is a
/// line break, not a space. For text whose author laid out lines by
/// hand, like a numbered list without blank lines between items.
pub(crate) fn render_markdown_lines(md: &str) -> String {
    render_markdown_with(md, true)
}

fn render_markdown_with(md: &str, hard_breaks: bool) -> String {
    use pulldown_cmark::{CodeBlockKind, Event, Options, Tag, TagEnd, html};
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_MATH);
    // Raw HTML is shown, not obeyed: a `<div>` in the source becomes
    // the CHARACTERS `<div>`. Dropping the event instead — which this
    // did — keeps the tag's text content, so `<script>alert(1)</script>`
    // came out as the words `alert(1)` in the prose. That silently
    // rewrites what someone wrote, and a transcript of agents
    // discussing HTML would be full of it.
    //
    // Link and image destinations go through `safe_destination`; see
    // there for why escaping them is not enough.
    //
    // Within a fenced code block: buffer the text events,
    // pass the buffered source through syntect, and emit the
    // resulting <pre><code class="hl">...</code></pre> directly.
    // Outside fenced blocks: hand events to pulldown-cmark's
    // `push_html` for the normal HTML rendering.
    let mut out = String::new();
    let mut buffer: Vec<Event<'_>> = Vec::new();
    let mut in_fenced: Option<String> = None; // Some(lang) while inside a fenced block
    let mut code_buf = String::new();
    // One entry per open link/image: whether its start was dropped,
    // so its end can be dropped with it and no other.
    let mut nested: Vec<bool> = Vec::new();
    let (shield, shielded) = Shield::new(md, opts);
    for piece in shield.pieces(&shielded, opts) {
        // An unsafe destination loses its tag, not its words: the
        // link text (or the image's alt) stays as prose, so the
        // sentence still reads and nothing is clickable. A blanked
        // `href=""` would still be a link, to this page.
        //
        // An image nests inside a link, so each END must find its own
        // START: a count of dropped starts would let a kept image's
        // `</img>` be eaten by the rejected link around it, folding
        // the link's visible words into the image's alt text (codex
        // on 2709ac1). A stack pairs them.
        let ev = match piece {
            // The only HTML that reaches `push_html` unescaped, and it
            // is built by `Math::to_html`, never taken from the source.
            Piece::Math(math) => Event::InlineHtml(math.to_html().into()),
            Piece::Md(ev) => match ev {
                Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
                Event::SoftBreak if hard_breaks => Event::HardBreak,
                Event::Start(Tag::Link { ref dest_url, .. })
                | Event::Start(Tag::Image { ref dest_url, .. }) => {
                    let drop = !safe_destination(dest_url);
                    nested.push(drop);
                    if drop {
                        continue;
                    }
                    ev
                }
                Event::End(TagEnd::Link | TagEnd::Image) => {
                    if nested.pop().unwrap_or(false) {
                        continue;
                    }
                    ev
                }
                other => other,
            },
        };
        match (&in_fenced, &ev) {
            (None, Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info)))) => {
                // Flush pending non-code events to push_html.
                if !buffer.is_empty() {
                    html::push_html(&mut out, buffer.drain(..));
                }
                in_fenced = Some(info.to_string());
                code_buf.clear();
            }
            (Some(lang), Event::Text(text)) => {
                code_buf.push_str(text);
                let _ = lang; // lang consumed at End below
            }
            (Some(lang), Event::End(TagEnd::CodeBlock)) => {
                let lang_hint = if lang.trim().is_empty() {
                    None
                } else {
                    Some(lang.trim())
                };
                let highlighted = crate::cli::html_highlight::highlight_block(lang_hint, &code_buf);
                out.push_str("<pre><code class=\"hl\">");
                out.push_str(&highlighted);
                out.push_str("</code></pre>");
                in_fenced = None;
                code_buf.clear();
            }
            (Some(_), _) => {
                // Other events inside a fenced block (rare —
                // pulldown emits only Text inside fences) are
                // dropped from the highlighted output. The
                // text accumulator above is the source of truth.
            }
            (None, _) => {
                buffer.push(ev);
            }
        }
    }
    if !buffer.is_empty() {
        html::push_html(&mut out, buffer.drain(..));
    }
    out
}

/// A markdown event, or a span of TeX math lifted out of the text.
enum Piece<'a> {
    Md(pulldown_cmark::Event<'a>),
    Math(Math<'a>),
}

/// TeX source together with the delimiters it was written between, so a
/// formula the converter rejects can be shown exactly as written.
#[derive(Clone)]
struct Math<'a> {
    tex: pulldown_cmark::CowStr<'a>,
    display: bool,
    open: &'static str,
    close: &'static str,
}

impl Math<'_> {
    fn source(&self) -> String {
        format!("{}{}{}", self.open, self.tex, self.close)
    }

    fn to_html(&self) -> String {
        use math_core::{LatexToMathML, MathCoreConfig, MathDisplay};
        static CONVERTER: std::sync::LazyLock<LatexToMathML> = std::sync::LazyLock::new(|| {
            let config = MathCoreConfig {
                // A `\label` becomes an `id`; prefixed, it cannot take
                // the name of an element the page's own script looks up.
                id_prefix: "math-".to_owned(),
                // Otherwise an unknown command renders as red text in
                // place of the formula rather than falling back to it.
                ignore_unknown_commands: false,
                ..MathCoreConfig::default()
            };
            LatexToMathML::new(config, Vec::new()).expect("an empty macro list always parses")
        });
        let display = if self.display {
            MathDisplay::Block
        } else {
            MathDisplay::Inline
        };
        // The converter is the safety boundary here: it escapes every
        // string it takes from the TeX, and refuses an `\href` or `\url`
        // whose scheme is not http, https or mailto. The tests below pin
        // both, so an upgrade that loosens either fails them.
        match CONVERTER.convert_with_local_state(&self.tex, display) {
            // A `<math>` cannot scroll by itself in every browser; the
            // span is what keeps a wide formula from widening the page.
            Ok(converted) => {
                if self.display {
                    format!("<span class=\"math-block\">{}</span>", converted.mathml)
                } else {
                    converted.mathml
                }
            }
            Err(_) => {
                let class = if self.display {
                    "math-src math-block"
                } else {
                    "math-src"
                };
                format!("<code class=\"{class}\">{}</code>", esc(&self.source()))
            }
        }
    }
}

/// Where math may be found in a markdown source, read from a first parse
/// whose inline interpretation is otherwise thrown away.
struct InlineLayout {
    /// Each block's inline content: a formula opens and closes in one.
    blocks: Vec<std::ops::Range<usize>>,
    /// Code spans, inline HTML, `$` math, images, autolinks and link
    /// destinations, sorted by start. A formula cannot open inside one,
    /// but one that opens inside a formula is TeX.
    exclusions: Vec<std::ops::Range<usize>>,
    /// From just past a line break to where the next line's content
    /// starts, so a formula's continuation lines lose exactly their
    /// container prefix (`> `, list indentation). A line whose start the
    /// parse does not reveal has no entry, and no formula crosses it.
    line_starts: std::collections::HashMap<usize, usize>,
}

impl InlineLayout {
    fn read(md: &str, opts: pulldown_cmark::Options) -> Self {
        use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};
        let inline_tag = |tag: &Tag<'_>| {
            matches!(
                tag,
                Tag::Emphasis
                    | Tag::Strong
                    | Tag::Strikethrough
                    | Tag::Superscript
                    | Tag::Subscript
                    | Tag::Link { .. }
                    | Tag::Image { .. }
            )
        };
        let inline_end = |end: &TagEnd| {
            matches!(
                end,
                TagEnd::Emphasis
                    | TagEnd::Strong
                    | TagEnd::Strikethrough
                    | TagEnd::Superscript
                    | TagEnd::Subscript
                    | TagEnd::Link
                    | TagEnd::Image
            )
        };
        let mut layout = InlineLayout {
            blocks: Vec::new(),
            exclusions: Vec::new(),
            line_starts: std::collections::HashMap::new(),
        };
        let mut block: Option<std::ops::Range<usize>> = None;
        let mut in_code_block = false;
        let mut cursor = 0;
        let mut after_break: Option<usize> = None;
        // Per open link: where its text ends so far, so the rest of its
        // source — `](dest "title")` — can be excluded.
        let mut links: Vec<usize> = Vec::new();
        for (ev, range) in Parser::new_ext(md, opts).into_offset_iter() {
            if let Some(after) = after_break.take() {
                // An end tag's range starts at its opening, before the
                // break; taking it would send the formula scan backwards.
                if range.start >= after {
                    let escape = range.start > after && md.as_bytes()[range.start - 1] == b'\\';
                    let start = if escape { range.start - 1 } else { range.start };
                    layout.line_starts.insert(after, start);
                }
            }
            if let Event::End(TagEnd::Link) = ev
                && let Some(text_end) = links.pop()
            {
                layout.exclusions.push(text_end..range.end);
            }
            if let Some(text_end) = links.last_mut() {
                *text_end = (*text_end).max(range.end);
            }
            match ev {
                Event::Start(Tag::CodeBlock(_)) => in_code_block = true,
                Event::End(TagEnd::CodeBlock) => in_code_block = false,
                _ => {}
            }
            let inline = !in_code_block
                && match &ev {
                    Event::Start(tag) => inline_tag(tag),
                    Event::End(end) => inline_end(end),
                    Event::Html(_) | Event::Rule => false,
                    _ => true,
                };
            if inline {
                let b = block.get_or_insert(cursor..range.end);
                b.end = b.end.max(range.end);
            } else if let Some(b) = block.take() {
                layout.blocks.push(b);
            }
            match &ev {
                Event::Code(_)
                | Event::InlineHtml(_)
                | Event::InlineMath(_)
                | Event::DisplayMath(_) => layout.exclusions.push(range.clone()),
                Event::Start(Tag::Image { .. })
                | Event::Start(Tag::Link {
                    link_type: LinkType::Autolink | LinkType::Email,
                    ..
                }) => layout.exclusions.push(range.clone()),
                Event::Start(Tag::Link { .. }) => links.push(range.start + 1),
                Event::SoftBreak | Event::HardBreak => after_break = Some(range.end),
                _ => {}
            }
            cursor = match ev {
                Event::Start(_) => range.start,
                _ => range.end,
            };
        }
        layout.blocks.extend(block);
        layout.exclusions.sort_by_key(|r| r.start);
        layout
    }

    /// Every `\(…\)` and `\[…\]` in the source, with its TeX.
    ///
    /// The scan reads the source as CommonMark does: `\` before ASCII
    /// punctuation is an escape pair, so `\\(` is an escaped backslash
    /// and then a `(`. Inside a formula it reads it as TeX does: `\`
    /// and the next character are one token, so `\\)` does not close.
    fn formulas(&self, md: &str) -> Vec<(std::ops::Range<usize>, Math<'static>)> {
        let bytes = md.as_bytes();
        let mut found = Vec::new();
        let mut exclusions = self.exclusions.iter().peekable();
        for block in &self.blocks {
            let mut i = block.start;
            while i < block.end {
                while exclusions.next_if(|r| r.start < i).is_some() {}
                if let Some(r) = exclusions.next_if(|r| r.start == i) {
                    i = r.end;
                    continue;
                }
                if bytes[i] != b'\\' {
                    i += 1;
                    continue;
                }
                let (close, display, open, close_str) = match bytes.get(i + 1) {
                    Some(b'(') => (b')', false, "\\(", "\\)"),
                    Some(b'[') => (b']', true, "\\[", "\\]"),
                    Some(b) if b.is_ascii_punctuation() => {
                        i += 2;
                        continue;
                    }
                    _ => {
                        i += 1;
                        continue;
                    }
                };
                match self.tex_until(md, i + 2, block.end, close) {
                    Some((end, tex)) => {
                        found.push((
                            i..end,
                            Math {
                                tex: tex.into(),
                                display,
                                open,
                                close: close_str,
                            },
                        ));
                        i = end;
                    }
                    None => i += 2,
                }
            }
        }
        found
    }

    /// The TeX from `from` to the `\` + `close` that ends it, and the
    /// offset past that delimiter.
    fn tex_until(&self, md: &str, from: usize, limit: usize, close: u8) -> Option<(usize, String)> {
        let bytes = md.as_bytes();
        let mut tex = String::new();
        let mut segment = from;
        let mut j = from;
        while j < limit {
            match (bytes[j], bytes.get(j + 1)) {
                (b'\\', Some(&next)) if next == close => {
                    tex.push_str(&md[segment..j]);
                    return Some((j + 2, tex));
                }
                (b'\\', Some(&next)) if next != b'\n' => j += 2,
                (b'\n', _) => {
                    tex.push_str(&md[segment..=j]);
                    j = *self.line_starts.get(&(j + 1))?;
                    segment = j;
                }
                _ => j += 1,
            }
        }
        None
    }
}

/// A markdown source with each `\(…\)` / `\[…\]` formula swapped for a
/// token markdown reads as one plain word, so no markdown rule can reach
/// into the TeX: the formula's bytes are not in what the second parse
/// sees. The token is built from a private-use character absent from the
/// source, so the source cannot forge one.
///
/// A formula lies within one block's lines, so the swap changes no block
/// structure and a token lands in prose text. Where the second parse
/// pairs a backtick or bracket the first did not, it can land in a code
/// span or link instead, and there it is put back as its source.
struct Shield {
    sentinel: char,
    formulas: Vec<Math<'static>>,
}

impl Shield {
    fn new(md: &str, opts: pulldown_cmark::Options) -> (Self, String) {
        let sentinel = ('\u{E000}'..='\u{F8FF}').find(|c| !md.contains(*c));
        let found = match sentinel {
            Some(_) => InlineLayout::read(md, opts).formulas(md),
            None => Vec::new(),
        };
        let mut shielded = String::with_capacity(md.len());
        let mut formulas = Vec::with_capacity(found.len());
        let mut copied = 0;
        let sentinel = sentinel.unwrap_or('\u{E000}');
        for (index, (range, math)) in found.into_iter().enumerate() {
            shielded.push_str(&md[copied..range.start]);
            shielded.push(sentinel);
            shielded.push_str(&index.to_string());
            shielded.push(sentinel);
            copied = range.end;
            formulas.push(math);
        }
        shielded.push_str(&md[copied..]);
        (Shield { sentinel, formulas }, shielded)
    }

    /// The formula a token at the start of `s` stands for, and the rest.
    fn token<'s>(&self, s: &'s str) -> Option<(&Math<'static>, &'s str)> {
        let (index, rest) = s.strip_prefix(self.sentinel)?.split_once(self.sentinel)?;
        Some((self.formulas.get(index.parse::<usize>().ok()?)?, rest))
    }

    /// `s` with every token put back as the formula's source: for a token
    /// that lands where a formula cannot render, like a code span the
    /// second parse found around it.
    fn unshield<'a>(&self, s: pulldown_cmark::CowStr<'a>) -> pulldown_cmark::CowStr<'a> {
        if !s.contains(self.sentinel) {
            return s;
        }
        let mut out = String::with_capacity(s.len());
        self.each_part(&s, |part| match part {
            Ok(text) => out.push_str(text),
            Err(math) => out.push_str(&math.source()),
        });
        out.into()
    }

    fn each_part(&self, mut s: &str, mut f: impl FnMut(Result<&str, &Math<'static>>)) {
        while let Some(at) = s.find(self.sentinel) {
            f(Ok(&s[..at]));
            match self.token(&s[at..]) {
                Some((math, rest)) => {
                    f(Err(math));
                    s = rest;
                }
                None => {
                    f(Ok(&s[at..]));
                    return;
                }
            }
        }
        f(Ok(s));
    }

    /// The shielded source's events with every formula as a
    /// [`Piece::Math`]: the shielded ones, and pulldown-cmark's own
    /// `$…$` / `$$…$$`, which it already keeps opaque.
    fn pieces<'a>(&self, shielded: &'a str, opts: pulldown_cmark::Options) -> Vec<Piece<'a>> {
        use pulldown_cmark::{Event, Parser, Tag};
        let mut pieces = Vec::new();
        for (ev, range) in Parser::new_ext(shielded, opts).into_offset_iter() {
            let ev = match ev {
                Event::Text(text) => {
                    self.each_part(&text, |part| {
                        pieces.push(match part {
                            Ok(text) => Piece::Md(Event::Text(text.to_owned().into())),
                            Err(math) => Piece::Math(math.clone()),
                        })
                    });
                    continue;
                }
                // pulldown-cmark takes `$5-$10` as the formula `5-`; a closing
                // `$` right before a digit is a price, as Pandoc rules too.
                Event::InlineMath(tex)
                    if shielded[range.end..].starts_with(|c: char| c.is_ascii_digit()) =>
                {
                    Event::Text(format!("${}$", self.unshield(tex)).into())
                }
                Event::InlineMath(tex) => {
                    pieces.push(Piece::Math(Math {
                        tex: self.unshield(tex),
                        display: false,
                        open: "$",
                        close: "$",
                    }));
                    continue;
                }
                Event::DisplayMath(tex) => {
                    pieces.push(Piece::Math(Math {
                        tex: self.unshield(tex),
                        display: true,
                        open: "$$",
                        close: "$$",
                    }));
                    continue;
                }
                Event::Code(code) => Event::Code(self.unshield(code)),
                Event::Html(raw) => Event::Html(self.unshield(raw)),
                Event::InlineHtml(raw) => Event::InlineHtml(self.unshield(raw)),
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }) => Event::Start(Tag::Link {
                    link_type,
                    dest_url: self.unshield(dest_url),
                    title: self.unshield(title),
                    id: self.unshield(id),
                }),
                Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    title,
                    id,
                }) => Event::Start(Tag::Image {
                    link_type,
                    dest_url: self.unshield(dest_url),
                    title: self.unshield(title),
                    id: self.unshield(id),
                }),
                other => other,
            };
            pieces.push(Piece::Md(ev));
        }
        pieces
    }
}

fn verdict_label(v: Verdict) -> &'static str {
    match v {
        Verdict::Continue => "CONTINUE",
        Verdict::Finished => "FINISHED",
        Verdict::RequestChanges => "REQUEST_CHANGES",
        Verdict::Unmarked => "(no verdict)",
    }
}

fn verdict_slug(v: Verdict) -> &'static str {
    match v {
        Verdict::Continue => "continue",
        Verdict::Finished => "finished",
        Verdict::RequestChanges => "request-changes",
        Verdict::Unmarked => "unmarked",
    }
}

fn verdict_marks_html(reviews: &[Review]) -> String {
    let mut s = String::new();
    for r in reviews {
        let (mark, title) = match r.verdict {
            Verdict::Continue => ("✓", format!("CONTINUE by {}", r.author)),
            Verdict::Finished => ("✓✓", format!("FINISHED by {}", r.author)),
            Verdict::RequestChanges => ("✗", format!("REQUEST_CHANGES by {}", r.author)),
            Verdict::Unmarked => ("●", format!("unmarked by {}", r.author)),
        };
        s.push_str(&format!(
            "<span class=\"mark mark-{}\" title=\"{}\">{}</span>",
            verdict_slug(r.verdict),
            esc(&title),
            mark
        ));
    }
    s
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

fn head_sha(repo: &Path) -> anyhow::Result<Option<CommitSha>> {
    Ok(crate::git_io::rev_parse_head(repo)?)
}

fn commit_subject(repo: &Path, sha: &CommitSha) -> String {
    crate::git_io::commit_subject_at(repo, sha)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// The commit message body (everything after the subject line
/// and its trailing blank). Empty when the commit has only a
/// subject.
fn commit_body(repo: &Path, sha: &CommitSha) -> String {
    crate::git_io::commit_body_at(repo, sha)
        .map(|b| b.trim().to_string())
        .unwrap_or_default()
}

/// Batch-fetch commit subjects via a single `git log` so the
/// index doesn't shell out per row.
fn collect_subjects(repo: &Path, head: Option<&CommitSha>) -> BTreeMap<String, String> {
    match head {
        Some(head) => crate::git_io::ancestor_subjects_at(repo, head).unwrap_or_default(),
        None => BTreeMap::new(),
    }
}

fn plan_body_at_commit(repo: &Path, event: &LogEvent) -> Option<String> {
    let sha = event_sha(event);
    let path = match event {
        LogEvent::PlanIntro { plan, .. }
        | LogEvent::PlanCommit { plan, .. }
        | LogEvent::PlanDeleted { plan, .. } => crate::init_facts::plan_md_rel(plan.as_str()),
        LogEvent::PlanFinalized { plan, .. } => crate::init_facts::finished_md_rel(plan.as_str()),
        LogEvent::AdHoc { .. } => return None,
    };
    crate::git_io::show_blob(repo, sha, std::path::Path::new(&path)).ok()
}

fn fmt_ts(ts: i64) -> String {
    use time::OffsetDateTime;
    use time::format_description::well_known::Rfc3339;
    OffsetDateTime::from_unix_timestamp(ts)
        .ok()
        .and_then(|dt| dt.format(&Rfc3339).ok())
        .unwrap_or_default()
}

/// The platform's opener, as a command with nothing to open yet. The
/// CLI runs it in the foreground; the TUI runs it off its loop with
/// its output kept off the raw screen (codex on 1764612).
pub(crate) fn opener() -> anyhow::Result<crate::proc_run::Spec> {
    #[cfg(target_os = "macos")]
    let prog = "open";
    #[cfg(target_os = "linux")]
    let prog = "xdg-open";
    #[cfg(target_os = "windows")]
    let prog = "explorer";
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        anyhow::bail!("no known opener for this platform");
    }
    #[allow(unreachable_code)]
    Ok(crate::proc_run::Spec::new(prog))
}

pub(crate) fn launch_opener(path: &Path) -> anyhow::Result<()> {
    use crate::proc_run::{Out, Stdin};
    let path_str = path.to_string_lossy().to_string();
    let cmd = opener().map_err(|e| anyhow::anyhow!("{e}; open `{path_str}` manually"))?;
    let prog = cmd.get_program().to_string_lossy().into_owned();
    let status = crate::proc_run::interactive(
        cmd.arg(&path_str)
            .stdin(Stdin::Inherit)
            .stdout(Out::Inherit)
            .stderr(Out::Inherit),
    )?;
    if !status.success() {
        anyhow::bail!("`{prog} {path_str}` exited non-zero");
    }
    Ok(())
}

// ─────────────────────── document chrome ────────────────────

fn write_doc_open_with_meta(out: &mut String, title: &str, css_rel: &str, extra_head: &str) {
    out.push_str("<!doctype html>\n<html lang=\"en\"><head>\n");
    out.push_str("<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n");
    out.push_str(extra_head);
    out.push_str(&format!("<title>{}</title>\n", esc(title)));
    out.push_str(&format!(
        "<link rel=\"stylesheet\" href=\"{}/style.css\">\n",
        esc(css_rel)
    ));
    // SYNCHRONOUS, in <head>, before <body> — applies the persisted theme
    // before first paint so there's no flash; try/catch so a file:// storage
    // block (Safari) falls through to the system-preference default.
    out.push_str(THEME_HEAD_SCRIPT);
    out.push_str("</head>\n<body>\n");
    out.push_str(THEME_TOGGLE_BTN);
}

fn write_doc_open(out: &mut String, title: &str, css_rel: &str) {
    out.push_str("<!doctype html>\n<html lang=\"en\"><head>\n");
    out.push_str("<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n");
    out.push_str(&format!("<title>{}</title>\n", esc(title)));
    out.push_str(&format!(
        "<link rel=\"stylesheet\" href=\"{}/style.css\">\n",
        esc(css_rel)
    ));
    // SYNCHRONOUS, in <head>, before <body> — applies the persisted theme
    // before first paint so there's no flash; try/catch so a file:// storage
    // block (Safari) falls through to the system-preference default.
    out.push_str(THEME_HEAD_SCRIPT);
    out.push_str("</head>\n<body>\n");
    out.push_str(THEME_TOGGLE_BTN);
}

fn write_doc_close(out: &mut String) {
    // Optional JS: walks `[data-iso]` and rewrites text to a
    // relative phrasing ("4h ago"). If JS is disabled the raw
    // ISO stays visible — load-bearing fallback.
    out.push_str("<script>");
    out.push_str(RELATIVE_TIME_JS);
    out.push_str(THEME_TOGGLE_JS);
    out.push_str("</script>\n");
    out.push_str("</body></html>\n");
}

/// Applies the persisted theme choice before first paint. Synchronous and
/// in `<head>`; only `dark`/`light` are honored (anything else / absent =
/// follow `prefers-color-scheme`). Storage access is guarded so a `file://`
/// block never breaks the page.
const THEME_HEAD_SCRIPT: &str = "<script>try{var t=localStorage.getItem('clank-theme');if(t==='dark'||t==='light')document.documentElement.dataset.theme=t;}catch(e){}</script>\n";

/// The corner toggle. `◐` is a placeholder; the script sets the real glyph.
const THEME_TOGGLE_BTN: &str = "<button class=\"theme-toggle\" id=\"theme-toggle\" type=\"button\" aria-label=\"Toggle color theme\" title=\"theme\">\u{25d0}</button>\n";

/// Cycles the toggle auto → light → dark, persisting best-effort (a `file://`
/// storage throw is swallowed → session-only). `auto` removes the attribute,
/// falling back to the `prefers-color-scheme` default.
const THEME_TOGGLE_JS: &str = r#"
(function(){
  var r=document.documentElement, b=document.getElementById('theme-toggle');
  if(!b) return;
  function g(m){ return m==='light'?'☀':m==='dark'?'☾':'◐'; }
  function cur(){ var d=r.getAttribute('data-theme'); return (d==='light'||d==='dark')?d:'auto'; }
  function lbl(){ b.textContent=g(cur()); b.title='theme: '+cur()+' · click to change'; }
  function set(m){
    if(m==='auto'){ r.removeAttribute('data-theme'); } else { r.setAttribute('data-theme', m); }
    try{ if(m==='auto'){ localStorage.removeItem('clank-theme'); } else { localStorage.setItem('clank-theme', m); } }catch(e){}
    lbl();
  }
  lbl();
  b.addEventListener('click', function(){ var o=['auto','light','dark']; set(o[(o.indexOf(cur())+1)%3]); });
})();
"#;

const RELATIVE_TIME_JS: &str = r#"
(function () {
  function rel(iso) {
    var t = Date.parse(iso);
    if (isNaN(t)) return iso;
    var s = Math.round((Date.now() - t) / 1000);
    var sign = s >= 0 ? '' : 'in ';
    var abs = Math.abs(s);
    if (s < 0) s = abs;
    var unit;
    if (abs < 60) { unit = abs + 's'; }
    else if (abs < 3600) { unit = Math.round(abs/60) + 'm'; }
    else if (abs < 86400) { unit = Math.round(abs/3600) + 'h'; }
    else if (abs < 86400*30) { unit = Math.round(abs/86400) + 'd'; }
    else if (abs < 86400*365) { unit = Math.round(abs/(86400*30)) + 'mo'; }
    else { unit = Math.round(abs/(86400*365)) + 'y'; }
    return sign + unit + (s >= 0 ? ' ago' : '');
  }
  var nodes = document.querySelectorAll('[data-iso]');
  for (var i = 0; i < nodes.length; i++) {
    var n = nodes[i];
    var iso = n.getAttribute('data-iso');
    n.title = iso;
    n.textContent = rel(iso);
  }
  document.querySelectorAll('.sha-copy').forEach(function (btn) {
    btn.addEventListener('click', function (ev) {
      ev.preventDefault();
      ev.stopPropagation();
      var full = btn.getAttribute('data-sha') || btn.textContent;
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(full).then(function () {
          btn.classList.add('copied');
          setTimeout(function () { btn.classList.remove('copied'); }, 1000);
        });
      }
    });
  });
})();
"#;

// ─────────────────────────── CSS ────────────────────────────

/// The dark ("phosphor console") palette — the SINGLE source, injected into
/// BOTH the `prefers-color-scheme: dark` rule and the `[data-theme="dark"]`
/// override so the two can never drift (ruthless 68b302c). Declarations only
/// (no selector). The dark-only visuals (grain/glow/vignette) are var toggles
/// so no RULE is duplicated — light turns them off.
const DARK_VARS: &str = "color-scheme: dark; \
--fg:#e8e4d8; --fg-dim:#8a847a; --bg:#0b0b0d; --rule:#221f1a; \
--pill-bg:rgba(255,180,84,.08); --pill-fg:#ffb454; --pill-border:rgba(255,180,84,.28); \
--code-bg:#131017; --accent:#ffb454; --link:#ffb454; \
--approve:#74c98a; --finished:#8ea6ff; --changes:#f07a6a; \
--add-bg:rgba(90,190,120,.10); --del-bg:rgba(230,90,80,.10); --hunk-hdr:#6f6a60; \
--grain:.03; --glow:0 0 14px rgba(255,180,84,.15); --glow-strong:0 0 16px rgba(255,180,84,.22); --vignette:rgba(255,180,84,.05); \
--hl-keyword:#c678dd; --hl-storage:#c678dd; --hl-constant:#d19a66; --hl-string:#98c379; --hl-comment:#6f6a60; --hl-entity:#61afef; --hl-support:#56b6c2; --hl-variable:#e06c75; --hl-punctuation:#8e8c89;";

/// The light palette (default `:root`) + the shared `--mono` and the light
/// (off) values of the dark-only toggles.
const LIGHT_ROOT: &str = r#":root {
  color-scheme: light;
  --fg:#1a1a1a; --fg-dim:#5a5a5a; --bg:#fbfbf9; --rule:#e5e2dd;
  --pill-bg:#ece7da; --pill-fg:#5a4a1c; --pill-border:transparent;
  --code-bg:#f4f1ea; --accent:#0a5b8a; --link:#0a5b8a;
  --approve:#157a3e; --finished:#3a4cc8; --changes:#b13e2c;
  --add-bg:#e5f5e9; --del-bg:#fde7e3; --hunk-hdr:#a0a4ac;
  --grain:0; --glow:none; --glow-strong:none; --vignette:transparent;
  --hl-keyword:#a626a4; --hl-storage:#a626a4; --hl-constant:#986801; --hl-string:#50a14f;
  --hl-comment:#5a5a5a; --hl-entity:#4078f2; --hl-support:#0184bc; --hl-variable:#e45649; --hl-punctuation:#5a5a5a;
  --mono: ui-monospace, "SF Mono", "JetBrains Mono", "Cascadia Code", Menlo, Consolas, monospace;
}"#;

/// Assemble style.css: light `:root`, then the dark palette applied via BOTH
/// the system-preference media query (the reliable auto-default) and the
/// `[data-theme="dark"]` manual override — single-sourced from `DARK_VARS` —
/// then the theme-agnostic rules.
fn css() -> String {
    format!(
        "{light}\n\
         @media (prefers-color-scheme: dark) {{ :root:not([data-theme=\"light\"]) {{ {dark} }} }}\n\
         :root[data-theme=\"dark\"] {{ {dark} }}\n\
         {rules}",
        light = LIGHT_ROOT,
        dark = DARK_VARS,
        rules = CSS_RULES,
    )
}

const CSS_RULES: &str = r#"* { box-sizing: border-box; }
html { font-feature-settings: "tnum"; background: var(--bg); }
body {
  margin: 0;
  font: 14px/1.6 var(--mono);
  color: var(--fg);
  min-height: 100vh;
  background:
    radial-gradient(130% 80% at 50% -8%, var(--vignette), transparent 55%),
    var(--bg);
}
/* film grain over everything — dark only (--grain is 0 in light) */
body::after {
  content: ""; position: fixed; inset: 0; pointer-events: none; opacity: var(--grain); z-index: 0;
  background-image: url("data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' width='120' height='120'><filter id='n'><feTurbulence type='fractalNoise' baseFrequency='.9' numOctaves='2'/></filter><rect width='100%' height='100%' filter='url(%23n)'/></svg>");
}
main, header.status, .plan-header, .commit-header { position: relative; z-index: 1; }
a { color: var(--link); }
.theme-toggle {
  position: fixed; top: .7rem; right: .7rem; z-index: 5;
  display: grid; place-items: center;
  width: 2rem; height: 2rem; border-radius: 999px;
  font: 500 1rem/1 var(--mono); color: var(--fg-dim);
  background: var(--pill-bg); border: 1px solid var(--rule); cursor: pointer;
}
.theme-toggle:hover { color: var(--accent); border-color: var(--pill-border); box-shadow: var(--glow); }
main, header.status {
  max-width: 880px;
  margin: 0 auto;
  padding: 1.25rem 1.5rem;
}
header.status { border-bottom: 1px solid var(--rule); }
header.status h1 { margin: 0 0 .25rem; font-size: 1.2rem; letter-spacing: .04em;
  text-shadow: var(--glow); }
.status-meta { color: var(--fg-dim); font-size: .9rem; margin-bottom: .75rem; }
.branch { color: var(--fg); font-weight: 600; }
.plan-list { list-style: none; margin: 0; padding: 0; }
.plan-list li { padding: .35rem 0; border-top: 1px solid var(--rule); }
.plan-list li:first-child { border-top: 0; }
.last-finished, .queue, .blocks { color: var(--fg-dim); font-size: .9rem; margin-top: .5rem; }
.empty { color: var(--fg-dim); font-style: italic; }
.plan-pill {
  display: inline-block;
  font: 600 .8rem/1 var(--mono);
  background: var(--pill-bg); color: var(--pill-fg);
  border: 1px solid var(--pill-border);
  padding: .15rem .5rem; border-radius: 999px;
}
a.plan-pill { text-decoration: none; }
a.plan-pill:hover { border-color: var(--accent); box-shadow: var(--glow); filter: brightness(1.05); }
.plan-header { max-width: 880px; margin: 0 auto; padding: 1rem 1.5rem; border-bottom: 1px solid var(--rule); }
.plan-header h1 { margin: .25rem 0; }
.plan-state { color: var(--fg-dim); font-size: .9rem; margin-top: .25rem; }
.gate { font-size: .8rem; padding: 0 .35rem; border-radius: 4px; }
.gate-continued { color: var(--approve); }
.gate-finished { color: var(--finished); }
.gate-changes_requested { color: var(--changes); }
h2 { font-size: 1rem; text-transform: uppercase; letter-spacing: .05em; color: var(--fg-dim); margin: 1rem 0 .5rem; }
.timeline { margin: 0; padding: 0; }
.umbrella { margin: .65rem 0; border-left: 3px solid var(--rule); padding-left: .6rem; }
.umbrella + .umbrella { margin-top: 1rem; }
.umbrella-header { font: 600 .8rem/1 var(--mono); margin-bottom: .25rem; }
.umbrella-adhoc > .umbrella-header { color: var(--fg-dim); }
.adhoc-label { display: inline-block; padding: .15rem .45rem; border-radius: 999px; background: transparent; color: var(--fg-dim); text-transform: lowercase; letter-spacing: .04em; }
.row {
  display: grid;
  grid-template-columns: 5rem 4.5rem 1fr auto auto;
  gap: .6rem;
  align-items: center;
  padding: .3rem .15rem;
  line-height: 1.25;
  border-top: 1px solid var(--rule);
}
.umbrella > .row:first-of-type { border-top: 0; }
.row:hover { background: var(--pill-bg); }
.row-link {
  display: contents;
  text-decoration: none; color: inherit;
}
.row > .sha-copy { justify-self: start; }
.sha { font: 500 .85rem/1 var(--mono); color: var(--fg-dim); }
.sha-copy {
  font: 500 .85rem/1 var(--mono);
  background: transparent;
  border: 0;
  color: var(--fg-dim);
  padding: .15rem .3rem;
  border-radius: 3px;
  cursor: pointer;
}
.sha-copy:hover { background: var(--pill-bg); color: var(--fg); }
.row:hover .sha-copy { color: var(--fg); }
.sha-copy.copied { color: var(--approve); }
.sha-copy.copied::after { content: " copied"; font-size: .75em; }
.commit-body {
  font: .9rem/1.45 var(--mono);
  background: var(--code-bg);
  border: 1px solid var(--rule);
  padding: .65rem .85rem;
  border-radius: 4px;
  margin: .5rem 0;
  white-space: pre-wrap;
  overflow-x: auto;
}
.kind { font: 600 .75rem/1 var(--mono); text-transform: uppercase; letter-spacing: .04em; color: var(--fg-dim); }
.kind-finish, .kind-intro { color: var(--finished); }
.kind-code, .kind-mixed { color: var(--approve); }
.kind-delete { color: var(--changes); }
.kind-history { color: var(--fg-dim); }
.subject { color: var(--fg); }
.marks { display: inline-flex; gap: .25rem; }
.mark { font: 600 .8rem/1 var(--mono); padding: 0 .2rem; border-radius: 3px; }
.mark-continue { color: var(--approve); }
.mark-finished { color: var(--finished); }
.mark-request-changes { color: var(--changes); }
.mark-unmarked { color: var(--fg-dim); }
.ts { font: 400 .8rem/1 var(--mono); color: var(--fg-dim); }
.crumb a { color: var(--link); text-decoration: none; font-size: .9rem; }
.commit-header { padding: 1rem 1.5rem; border-bottom: 1px solid var(--rule); max-width: 880px; margin: 0 auto; }
.commit-header h1 { margin: .25rem 0; font: 500 1.4rem/1 var(--mono); color: var(--accent);
  text-shadow: var(--glow-strong); }
.commit-header .subject { font-size: 1.05rem; margin: .25rem 0; }
.sha-full code { font-size: .8rem; color: var(--fg-dim); }
section { padding: 1rem 0; border-top: 1px solid var(--rule); }
section:first-of-type { border-top: 0; }
section h3 { font-size: .9rem; text-transform: uppercase; letter-spacing: .05em; color: var(--fg-dim); margin: 0 0 .75rem; }
.md { line-height: 1.55; }
.md h1, .md h2, .md h3 { margin: 1.25rem 0 .5rem; }
.md h1 { font-size: 1.4rem; }
.md h2 { font-size: 1.15rem; text-transform: none; color: inherit; letter-spacing: 0; }
.md h3 { font-size: 1rem; text-transform: none; color: inherit; letter-spacing: 0; }
.md p { margin: .65rem 0; }
.md code { font: .9em var(--mono); background: var(--code-bg); border: 1px solid var(--rule); padding: 0 .25rem; border-radius: 3px; }
.md pre { background: var(--code-bg); border: 1px solid var(--rule); padding: .75rem; border-radius: 4px; overflow-x: auto; }
.md pre code { background: transparent; border: 0; padding: 0; }
.md ul, .md ol { padding-left: 1.5rem; }
.md blockquote { border-left: 3px solid var(--rule); margin: .5rem 0; padding: .1rem .75rem; color: var(--fg-dim); }
.md math { font-size: 1.1em; }
.md .math-block { display: block; margin: .65rem 0; overflow-x: auto; overflow-y: hidden; }
.md code.math-block { padding: .5rem .75rem; white-space: pre-wrap; }
.review { padding: .6rem 1rem; border: 1px solid var(--rule); border-left: 3px solid var(--rule); border-radius: 4px; margin-bottom: .75rem; background: rgba(255,255,255,.012); }
.review.verdict-continue { border-left-color: var(--approve); }
.review.verdict-finished { border-left-color: var(--finished); }
.review.verdict-request-changes { border-left-color: var(--changes); }
.review header { margin-bottom: .35rem; }
.review .verdict { font: 600 .75rem/1 var(--mono); margin-left: .35rem; padding: .15rem .4rem; border-radius: 3px; text-transform: uppercase; letter-spacing: .04em; }
.review.verdict-continue .verdict { color: var(--approve); background: rgba(116,201,138,.12); }
.review.verdict-finished .verdict { color: var(--finished); background: rgba(142,166,255,.12); }
.review.verdict-request-changes .verdict { color: var(--changes); background: rgba(240,122,106,.12); }
.review .summary { margin: .25rem 0 .5rem; font-weight: 500; }
.file { margin: .5rem 0; }
.file summary { font: 500 .9rem/1.4 var(--mono); cursor: pointer; padding: .25rem .45rem; background: var(--code-bg); border: 1px solid var(--rule); border-radius: 3px; }
.file.named { font: 500 .9rem/1.4 var(--mono); padding: .25rem .45rem; background: var(--code-bg); border: 1px solid var(--rule); border-radius: 3px; display: flex; gap: .6rem; justify-content: space-between; flex-wrap: wrap; }
.file.named .what { color: var(--fg-dim); font-weight: 400; }
.omitted { font: .85rem/1.4 var(--mono); color: var(--fg-dim); margin: .5rem 0; }
.hunk { font: .8rem/1.25 var(--mono); margin: .35rem 0; background: var(--bg); border: 1px solid var(--rule); border-radius: 3px; overflow-x: auto; }
.line {
  display: grid;
  grid-template-columns: 3.2em 3.2em 1.1em 1fr;
  white-space: pre;
}
.line .ln {
  text-align: right;
  padding: 0 .35em;
  color: var(--hunk-hdr);
  user-select: none;
  font-feature-settings: "tnum";
}
.line .sign { text-align: center; color: var(--fg-dim); }
.line .src { padding-right: .35em; }
.line.add { background: var(--add-bg); }
.line.del { background: var(--del-bg); }
.line.hunk-hdr { background: var(--code-bg); color: var(--hunk-hdr); padding: .1rem 0; grid-template-columns: 1fr; }
.line.hunk-hdr .src { padding-left: .5rem; }
.line.meta { color: var(--fg-dim); }
/* syntect class colors — themed via vars (light + dark palettes) */
.hl-keyword { color: var(--hl-keyword); }
.hl-storage { color: var(--hl-storage); }
.hl-constant { color: var(--hl-constant); }
.hl-string { color: var(--hl-string); }
.hl-comment { color: var(--hl-comment); font-style: italic; }
.hl-entity { color: var(--hl-entity); }
.hl-support { color: var(--hl-support); }
.hl-variable { color: var(--hl-variable); }
.hl-punctuation { color: var(--hl-punctuation); }
@media print {
  .row-link:hover { background: transparent; }
  details > summary { list-style: none; }
}
"#;

#[cfg(test)]
mod tests {

    fn diff_repo() -> tempfile::TempDir {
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
        dir
    }

    fn commit_all(repo: &Path, msg: &str) -> CommitSha {
        for args in [vec!["add", "-A"], vec!["commit", "-qm", msg]] {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(&args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        }
        let head = String::from_utf8(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        CommitSha::parse(head.trim()).unwrap()
    }

    fn render(repo: &Path, sha: &CommitSha) -> String {
        let changed = crate::git_io::commit_changed_paths(repo, sha.as_str()).unwrap();
        render_changed_files(repo, sha, &changed)
    }

    /// A deleted file's body is never shown — and, because it is never
    /// FETCHED, never held either. This is the 166 GB.
    #[test]
    fn a_deleted_file_is_a_row_not_its_former_contents() {
        let dir = diff_repo();
        let repo = dir.path();
        let needle = "UNMISTAKABLE-DELETED-CONTENT";
        let body: String = (0..50_000).map(|i| format!("{needle} {i}\n")).collect();
        std::fs::write(repo.join("huge.json"), &body).unwrap();
        std::fs::write(repo.join("keep.txt"), "a\n").unwrap();
        commit_all(repo, "add");
        std::fs::remove_file(repo.join("huge.json")).unwrap();
        let sha = commit_all(repo, "delete it");

        let html = render(repo, &sha);
        assert!(
            !html.contains(needle),
            "the deleted content must not be on the page ({} bytes)",
            html.len()
        );
        assert!(html.contains("huge.json"), "but the path is: {html}");
        assert!(html.contains("deleted"), "and what happened to it: {html}");
        assert!(html.contains("50000"), "and how much went: {html}");
        assert!(
            html.len() < 4096,
            "a deletion costs a row: {} bytes",
            html.len()
        );
    }

    /// The three changes `--numstat` cannot tell apart, each rendered
    /// for what it IS: only the deletion becomes a row.
    #[test]
    fn a_lines_only_edit_and_an_emptied_file_are_not_deletions() {
        let dir = diff_repo();
        let repo = dir.path();
        std::fs::write(repo.join("keep.txt"), "a\nb\nc\n").unwrap();
        std::fs::write(repo.join("empty.txt"), "p\nq\n").unwrap();
        std::fs::write(repo.join("gone.txt"), "x\ny\n").unwrap();
        commit_all(repo, "base");
        std::fs::write(repo.join("keep.txt"), "a\n").unwrap();
        std::fs::write(repo.join("empty.txt"), "").unwrap();
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        let sha = commit_all(repo, "change");

        let html = render(repo, &sha);
        // The edits keep their hunks: `b` and `c` were removed from
        // keep.txt and the page shows the removal.
        assert!(html.contains("@@"), "the modifications keep hunks: {html}");
        assert!(html.contains("keep.txt") && html.contains("empty.txt"));
        // And only the real deletion is summarised as one.
        let deleted_rows = html.matches("deleted").count();
        assert_eq!(deleted_rows, 1, "one deletion, not three: {html}");
    }

    /// Binary is named as binary and inlined nowhere — including a
    /// DELETED binary, whose status and lack of counts must both show.
    #[test]
    fn binary_is_named_never_inlined() {
        let dir = diff_repo();
        let repo = dir.path();
        std::fs::write(repo.join("pic.bin"), [0u8, 1, 2, 0, 3]).unwrap();
        std::fs::write(repo.join("old.bin"), [0u8, 9, 0, 9]).unwrap();
        commit_all(repo, "add binary");
        std::fs::write(repo.join("pic.bin"), vec![0u8; 200_000]).unwrap();
        std::fs::remove_file(repo.join("old.bin")).unwrap();
        std::fs::write(repo.join("new.bin"), [0u8, 7, 0, 7]).unwrap();
        let sha = commit_all(repo, "change binary");

        let html = render(repo, &sha);
        // A row, not a patch: the row form is the proof that the bytes
        // were never fetched.
        assert!(
            html.contains("<span class=\"path\">pic.bin</span>"),
            "named in a summary row: {html}"
        );
        assert!(html.contains("binary, changed"), "{html}");
        assert!(
            html.contains("deleted, binary"),
            "a deleted binary says both: {html}"
        );
        assert!(html.contains("added, binary"), "and an added one: {html}");
        assert!(!html.contains("@@"), "no hunks for binary: {html}");
        assert!(html.len() < 4096, "{} bytes", html.len());
    }

    /// ONE line, tens of megabytes of it. A line cap does not bound
    /// this; a byte cap does.
    #[test]
    fn one_enormous_line_is_still_bounded() {
        let dir = diff_repo();
        let repo = dir.path();
        std::fs::write(repo.join("min.json"), "{}\n").unwrap();
        commit_all(repo, "base");
        // 8 MB on a single line, no newlines inside it.
        let one_line = format!("{{\"a\":\"{}\"}}\n", "x".repeat(8 * 1024 * 1024));
        std::fs::write(repo.join("min.json"), &one_line).unwrap();
        let sha = commit_all(repo, "minified");

        let html = render(repo, &sha);
        assert!(
            html.len() < PAGE_BYTE_BUDGET,
            "a single line must not escape the budget: {} bytes",
            html.len()
        );
        // Cut, not dropped: the file is still shown, and the page says
        // where the rest lives.
        assert!(html.contains("@@"), "the patch is still shown: {html}");
        assert!(
            html.contains("is cut here"),
            "and says it was cut: {}",
            &html[..600.min(html.len())]
        );
    }

    /// Escaping expands: one `<` becomes four bytes. The budget is
    /// spent in RENDERED bytes, so a page cannot quadruple its way
    /// past the ceiling.
    #[test]
    fn rendered_expansion_is_counted_against_the_budget() {
        let dir = diff_repo();
        let repo = dir.path();
        // 20 KiB of source that renders to about 1 MiB — the worst
        // case, four-byte lines of `<&>`. Twelve of them are 240 KiB
        // of source and 12 MiB of page: counting source bytes would
        // admit every one, counting rendered bytes admits four.
        let spiky: String = (0..5_000).map(|_| "<&>\n").collect();
        for i in 0..12 {
            std::fs::write(repo.join(format!("angle{i}.txt")), "x\n").unwrap();
        }
        commit_all(repo, "base");
        for i in 0..12 {
            std::fs::write(repo.join(format!("angle{i}.txt")), &spiky).unwrap();
        }
        let sha = commit_all(repo, "spiky");

        let html = render(repo, &sha);
        assert!(
            html.len() <= PAGE_BYTE_BUDGET,
            "the ceiling is the ceiling: {} bytes",
            html.len()
        );
        // Some rendered, some named: a page that showed everything did
        // not count expansion, and a page that showed nothing would
        // pass the size assertion without proving anything.
        assert!(html.contains("@@"), "some files are shown");
        assert!(
            html.contains("class=\"file named\""),
            "and the overflow becomes rows: {} bytes, {} rows",
            html.len(),
            html.matches("class=\"file named\"").count()
        );
    }

    /// A big MANY-LINE text file is shown as far as the cap and says
    /// where the rest is. This is what the derived cap buys: pick it
    /// too large and this file renders past the page ceiling and
    /// becomes a row. A single long line cannot prove it — that
    /// renders as one cheap row either way.
    #[test]
    fn a_big_many_line_file_is_shown_as_far_as_the_cap() {
        let dir = diff_repo();
        let repo = dir.path();
        std::fs::write(repo.join("many.txt"), "x\n").unwrap();
        commit_all(repo, "base");
        let many: String = (0..100_000).map(|i| format!("line {i}\n")).collect();
        assert!(many.len() > FILE_BYTE_BUDGET * 4, "bigger than the cap");
        std::fs::write(repo.join("many.txt"), &many).unwrap();
        let sha = commit_all(repo, "many lines");

        let html = render(repo, &sha);
        assert!(html.contains("@@"), "shown, not reduced to a row");
        assert!(html.contains("is cut here"), "and says it was cut");
        assert!(
            !html.contains("class=\"file named\""),
            "a cut patch is not also a row"
        );
        assert!(html.len() < PAGE_BYTE_BUDGET, "{} bytes", html.len());
    }

    /// Enough files to exhaust the ceiling on summaries alone: the
    /// page still ends properly, and says how many it did not name.
    #[test]
    fn summaries_are_capped_and_the_rest_are_counted() {
        let dir = diff_repo();
        let repo = dir.path();
        for i in 0..(SUMMARY_ROW_CAP + 50) {
            std::fs::write(repo.join(format!("f{i}.bin")), [0u8, 1, 0, 2]).unwrap();
        }
        let sha = commit_all(repo, "many binaries");

        let html = render(repo, &sha);
        assert!(
            html.matches("class=\"file named\"").count() <= SUMMARY_ROW_CAP,
            "rows are capped"
        );
        assert!(
            html.contains("further file(s) omitted"),
            "and the rest are counted: {html}"
        );
        // The row's class must be one the stylesheet actually carries:
        // `.file summary` is a descendant selector for a <details>'s
        // own <summary> and matches no compound class.
        let sheet = css();
        for rule in [".file.named {", ".file.named .what {", ".omitted {"] {
            assert!(sheet.contains(rule), "the stylesheet styles {rule}");
        }
        assert!(html.len() < PAGE_BYTE_BUDGET, "{} bytes", html.len());
    }

    /// Two-byte lines: a file of blank additions costs almost nothing
    /// to fetch and about two hundred rendered bytes a line. No
    /// source-to-rendered ratio survives this, so the page must
    /// enforce its ceiling per element and still SHOW the prefix.
    #[test]
    fn a_file_of_very_short_lines_is_shown_and_cut() {
        let dir = diff_repo();
        let repo = dir.path();
        std::fs::write(repo.join("blank.txt"), "x\n").unwrap();
        commit_all(repo, "base");
        let blanks: String = std::iter::repeat_n("\n", 100_000).collect();
        std::fs::write(repo.join("blank.txt"), &blanks).unwrap();
        let sha = commit_all(repo, "blank lines");

        let html = render(repo, &sha);
        assert!(html.len() <= PAGE_BYTE_BUDGET, "{} bytes", html.len());
        assert!(
            html.contains("@@"),
            "shown, not reduced to a row: {}",
            html.len()
        );
        assert!(
            html.contains("cut here"),
            "and says so: {}",
            &html[html.len().saturating_sub(400)..]
        );
        assert!(
            html.trim_end().ends_with("</p>") || html.trim_end().ends_with("</details>"),
            "ending on a closed element: {}",
            &html[html.len().saturating_sub(200)..]
        );
    }

    /// A patch that nearly fills the ceiling, then more files than the
    /// remainder can show. Every one of those appends is checked, so
    /// the page ends inside the ceiling — and the files it could not
    /// show are still NAMED, because names have their own reserve.
    #[test]
    fn a_nearly_full_page_still_names_what_it_cannot_show() {
        let dir = diff_repo();
        let repo = dir.path();
        std::fs::write(repo.join("big.txt"), "x\n").unwrap();
        commit_all(repo, "base");
        let blanks: String = std::iter::repeat_n("\n", 100_000).collect();
        std::fs::write(repo.join("big.txt"), &blanks).unwrap();
        // `z` so these sort AFTER the patch: rows placed before the
        // page fills up fit trivially and test nothing. Long enough
        // that the capped rows then WANT more than their reserve,
        // which is what makes the check on each one load-bearing.
        for i in 0..SUMMARY_ROW_CAP {
            let name = format!("z{i:03}-{}.bin", "n".repeat(240));
            std::fs::write(repo.join(name), [0u8, 1, 0, 2]).unwrap();
        }
        let sha = commit_all(repo, "a big patch and many binaries");

        let html = render(repo, &sha);
        assert!(
            html.len() <= PAGE_BYTE_BUDGET,
            "the real ceiling, tail included: {} bytes",
            html.len()
        );
        assert!(html.contains("@@"), "the patch is shown");
        assert!(
            html.contains("class=\"file named\""),
            "and the binaries are named"
        );
        // The rows wanted more than their reserve, so some were
        // tallied rather than overspending the ceiling.
        let rows = html.matches("class=\"file named\"").count();
        assert!(rows < SUMMARY_ROW_CAP, "rows stop at the reserve: {rows}");
        assert!(html.contains("further file(s) omitted"), "and are counted");
    }

    /// The bug the deletion skip cannot survive on its own: a file
    /// actually named `a*.txt` fetched as a pathspec brings back its
    /// deleted sibling, and the renderer would show that instead.
    #[test]
    fn a_glob_shaped_name_shows_its_own_patch_only() {
        let dir = diff_repo();
        let repo = dir.path();
        std::fs::write(repo.join("a*.txt"), "STAR_WAS_HERE\n").unwrap();
        std::fs::write(repo.join("a!.txt"), "BANG_MUST_NOT_APPEAR\n").unwrap();
        commit_all(repo, "base");
        std::fs::write(repo.join("a*.txt"), "STAR_IS_CHANGED\n").unwrap();
        std::fs::remove_file(repo.join("a!.txt")).unwrap();
        let sha = commit_all(repo, "star and bang");

        let html = render(repo, &sha);
        assert!(
            !html.contains("BANG_MUST_NOT_APPEAR"),
            "a deleted body reached the page through a glob: {html}"
        );
        assert!(html.contains("STAR_IS_CHANGED"), "its own patch: {html}");
        // And the deletion is still named for what it is.
        assert!(html.contains("a!.txt"), "{html}");
    }

    /// The page's own words, un-escaped and RUN. Asserting the string
    /// a test itself composed proves only that two copies of the same
    /// mistake agree — and they did: `--literal-pathspecs` plus a
    /// `:(literal)` prefix cancel out, so every command the page
    /// printed found nothing.
    #[test]
    fn the_recovery_command_the_page_prints_returns_the_patch() {
        let dir = diff_repo();
        let repo = dir.path();
        // An ordinary name, and one carrying both a glob character and
        // an apostrophe.
        let names = ["plain.txt", "it's a*.txt"];
        for n in names {
            std::fs::write(repo.join(n), "x\n").unwrap();
        }
        std::fs::write(repo.join("it's a!.txt"), "DECOY_MUST_NOT_APPEAR\n").unwrap();
        commit_all(repo, "base");
        // One long line each: past the acquisition cap, so both are cut
        // and both get a notice, yet each renders as one cheap row.
        for (i, n) in names.iter().enumerate() {
            let line = format!("MARKER{i}{}\n", "x".repeat(400_000));
            std::fs::write(repo.join(n), line).unwrap();
        }
        std::fs::remove_file(repo.join("it's a!.txt")).unwrap();
        let sha = commit_all(repo, "long lines");

        let html = render(repo, &sha);
        let unescape = |s: &str| {
            s.replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&amp;", "&")
        };
        let commands: Vec<String> = html
            .split("<code>")
            .skip(1)
            .filter_map(|s| s.split("</code>").next())
            .map(unescape)
            .collect();
        assert_eq!(
            commands.len(),
            2,
            "a command per cut file: {}",
            html.matches("cut here").count()
        );

        let mut markers_found = Vec::new();
        for cmd in &commands {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .current_dir(repo)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "`{cmd}` failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                text.contains("@@"),
                "`{cmd}` returned no patch ({} bytes)",
                text.len()
            );
            assert!(
                !text.contains("DECOY_MUST_NOT_APPEAR"),
                "`{cmd}` reached another file"
            );
            for i in 0..names.len() {
                if text.contains(&format!("MARKER{i}")) {
                    markers_found.push(i);
                }
            }
        }
        markers_found.sort_unstable();
        assert_eq!(
            markers_found,
            vec![0, 1],
            "each command returns its own file, and only it"
        );
    }

    /// A quote in a path must not end the shell word the page offers.
    #[test]
    fn the_recovery_command_is_one_shell_word() {
        assert_eq!(shell_word("it's a*.txt"), "'it'\\''s a*.txt'");
        let long = "x".repeat(NOTE_PATH_MAX + 1);
        let sha = CommitSha::parse("0123456789abcdef0123456789abcdef01234567").unwrap();
        let notice = cut_notice(&sha, &long, false);
        assert!(
            !notice.contains("git "),
            "a path too long to spell gets no command rather than a wrong one"
        );
        assert!(notice.len() < TAIL_RESERVE, "{} bytes", notice.len());
    }

    fn a_change(status: char, path: &str) -> crate::git_io::ChangedPath {
        crate::git_io::ChangedPath {
            status,
            path: path.to_string(),
            from: None,
            counts: match status {
                'B' => crate::git_io::Counts::Binary,
                _ => crate::git_io::Counts::Lines(1, 1),
            },
        }
    }

    /// A real one-hunk patch, small enough that the byte ceiling
    /// cannot be what stops the page — otherwise it would mask the
    /// fetch limit.
    ///
    /// Built by joining whole lines. A `\` continuation inside the
    /// literal is not safe: cargo fmt joined the lines and kept the
    /// indentation as CONTENT, so nothing began with `@@` and every
    /// fixture parsed to a file with no hunks (codex on 56e3d2b).
    fn a_tiny_patch(path: &str) -> crate::git_io::BoundedOutput {
        let lines = [
            format!("diff --git a/{path} b/{path}"),
            format!("--- a/{path}"),
            format!("+++ b/{path}"),
            "@@ -3,3 +7,3 @@".to_string(),
            " kept".to_string(),
            "-old".to_string(),
            "+new".to_string(),
            // A context line AFTER the removal, or a removal that
            // fails to advance the old-side number renders the same.
            " tail".to_string(),
        ];
        crate::git_io::BoundedOutput {
            bytes: format!("{}\n", lines.join("\n")).into_bytes(),
            truncated: false,
        }
    }

    fn a_sha() -> CommitSha {
        CommitSha::parse("0123456789abcdef0123456789abcdef01234567").unwrap()
    }

    /// The page reads at most its cap, however many files changed.
    /// Asserted on the FETCH COUNT, because the cost is the reading.
    #[test]
    fn a_page_attempts_no_more_fetches_than_its_cap() {
        let changed: Vec<_> = (0..FETCH_CAP + 25)
            .map(|i| a_change('M', &format!("f{i:03}.txt")))
            .collect();
        let mut attempts = 0usize;
        let html = render_changed_files_with(&a_sha(), &changed, |path| {
            attempts += 1;
            Some(a_tiny_patch(path))
        });
        assert_eq!(attempts, FETCH_CAP, "the cap is on the reading");
        assert_eq!(
            html.matches("<details open class=\"file\">").count(),
            FETCH_CAP,
            "and what it read is what it shows"
        );
        assert_eq!(
            html.matches("class=\"file named\"").count(),
            25,
            "the rest are named: {}",
            html.len()
        );
        assert!(html.len() < PAGE_BYTE_BUDGET / 2, "the ceiling never bit");
    }

    /// A fetch that fails leaves nothing on the page and still cost a
    /// subprocess, so it must spend its attempt. Counting successes
    /// would let 39,000 failures through.
    #[test]
    fn a_failed_fetch_still_spends_its_attempt() {
        let changed: Vec<_> = (0..FETCH_CAP + 25)
            .map(|i| a_change('M', &format!("f{i:03}.txt")))
            .collect();
        let mut attempts = 0usize;
        let html = render_changed_files_with(&a_sha(), &changed, |_| {
            attempts += 1;
            None
        });
        assert_eq!(attempts, FETCH_CAP, "failures are attempts");
        assert!(!html.contains("@@"), "nothing was shown");
        assert_eq!(
            html.matches("class=\"file named\"").count(),
            FETCH_CAP + 25,
            "and every file is named"
        );
    }

    /// An empty or unparsable result is the same subprocess as a
    /// patch. Only the successes would be counted if the tally sat
    /// after the parse.
    #[test]
    fn an_unparsable_fetch_still_spends_its_attempt() {
        let changed: Vec<_> = (0..FETCH_CAP + 5)
            .map(|i| a_change('M', &format!("f{i:03}.txt")))
            .collect();
        let mut attempts = 0usize;
        render_changed_files_with(&a_sha(), &changed, |_| {
            attempts += 1;
            Some(crate::git_io::BoundedOutput {
                bytes: Vec::new(),
                truncated: false,
            })
        });
        assert_eq!(attempts, FETCH_CAP);
    }

    /// Deletions and binaries cost nothing, so they must not spend the
    /// budget — or a commit that deleted 39,000 files would show none
    /// of the ones it changed.
    #[test]
    fn skipped_files_do_not_spend_the_fetch_budget() {
        let mut changed: Vec<_> = (0..500)
            .map(|i| a_change('D', &format!("gone{i:03}.txt")))
            .collect();
        changed.extend((0..300).map(|i| a_change('B', &format!("pic{i:03}.bin"))));
        changed.extend((0..FETCH_CAP).map(|i| a_change('M', &format!("real{i:03}.txt"))));
        let mut attempts = 0usize;
        let html = render_changed_files_with(&a_sha(), &changed, |path| {
            attempts += 1;
            Some(a_tiny_patch(path))
        });
        assert_eq!(attempts, FETCH_CAP, "every real change was read");
        assert_eq!(
            html.matches("<details open class=\"file\">").count(),
            FETCH_CAP,
            "and shown"
        );
    }

    /// Under the cap, a patch renders every row of itself: the hunk
    /// header, the context, the removal and the addition, with the
    /// line numbers each of them advances.
    ///
    /// Asserted whole. The counting tests above pass on a file with
    /// NO hunks — `<details>` is emitted either way — so only the
    /// complete output can tell a rendered patch from an empty shell,
    /// which is how a fixture with a broken `@@` line went unnoticed.
    #[test]
    fn a_file_under_the_cap_renders_every_row_of_its_patch() {
        let changed = vec![a_change('M', "f0.txt")];
        let html = render_changed_files_with(&a_sha(), &changed, |path| Some(a_tiny_patch(path)));
        let expected = concat!(
            "  <details open class=\"file\"><summary>f0.txt</summary>\n",
            "    <div class=\"hunk\">\n",
            "      <div class=\"line hunk-hdr\"><span class=\"src\">@@ -3,3 +7,3 @@</span></div>\n",
            "      <div class=\"line ctx\"><span class=\"ln old\">3</span>",
            "<span class=\"ln new\">7</span><span class=\"sign\"> </span>",
            "<span class=\"src\"><span class=\"hl-text hl-plain\">kept\n</span></span></div>\n",
            "      <div class=\"line del\"><span class=\"ln old\">4</span>",
            "<span class=\"ln new\"></span><span class=\"sign\">-</span>",
            "<span class=\"src\"><span class=\"hl-text hl-plain\">old\n</span></span></div>\n",
            "      <div class=\"line add\"><span class=\"ln old\"></span>",
            "<span class=\"ln new\">8</span><span class=\"sign\">+</span>",
            "<span class=\"src\"><span class=\"hl-text hl-plain\">new\n</span></span></div>\n",
            "      <div class=\"line ctx\"><span class=\"ln old\">5</span>",
            "<span class=\"ln new\">9</span><span class=\"sign\"> </span>",
            "<span class=\"src\"><span class=\"hl-text hl-plain\">tail\n</span></span></div>\n",
            "    </div>\n",
            "  </details>\n",
        );
        assert_eq!(html, expected);
    }

    /// Under the cap nothing is withheld: every file is read and shown.
    #[test]
    fn every_file_under_the_cap_is_still_fetched() {
        let changed: Vec<_> = (0..3)
            .map(|i| a_change('M', &format!("f{i}.txt")))
            .collect();
        let mut attempts = 0usize;
        let html = render_changed_files_with(&a_sha(), &changed, |path| {
            attempts += 1;
            Some(a_tiny_patch(path))
        });
        assert_eq!(attempts, 3);
        assert_eq!(html.matches("<details open class=\"file\">").count(), 3);
        assert!(
            !html.contains("class=\"file named\""),
            "nothing was withheld: {html}"
        );
    }

    /// The ordinary case is untouched.
    #[test]
    fn a_small_diff_still_renders_its_hunks() {
        let dir = diff_repo();
        let repo = dir.path();
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        commit_all(repo, "base");
        std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let sha = commit_all(repo, "add a line");

        let html = render(repo, &sha);
        assert!(html.contains("a.txt"), "{html}");
        assert!(html.contains("@@"), "hunk header: {html}");
        assert!(html.contains("three"), "the added line: {html}");
        assert!(!html.contains("omitted"), "nothing was omitted: {html}");
    }
    use super::*;

    #[test]
    fn loading_page_building_state_shows_count_and_refreshes() {
        let html = render_loading_page(
            "commit a1b2c3d",
            LoadingState::Building { done: 7, total: 16 },
        );
        assert!(html.contains("7 / 16 pages"), "count: {html}");
        assert!(html.contains("commit a1b2c3d"), "target label");
        // Self-refreshing while building.
        assert!(html.contains(r#"<meta http-equiv="refresh" content="1">"#));
        // No white flash: dark bg set inline + color-scheme.
        assert!(html.contains(r#"<html lang="en" style="background:#0b0b0d">"#));
        assert!(html.contains(r#"content="dark""#));
        // Some cells filled, some track.
        assert!(html.contains('\u{2593}') && html.contains('\u{2591}'));
    }

    #[test]
    fn loading_page_done_state_redirects_to_the_relative_target() {
        let html = render_loading_page(
            "commit a1b2c3d",
            LoadingState::Done {
                url: "commit/abcdef.html",
            },
        );
        // EXACT relative redirect — never absolute / wrong-based (file://).
        assert!(
            html.contains(r#"<meta http-equiv="refresh" content="0; url=commit/abcdef.html">"#),
            "redirect: {html}"
        );
    }

    #[test]
    fn loading_page_error_state_stops_refreshing() {
        let html = render_loading_page(
            "commit a1b2c3d",
            LoadingState::Error {
                message: "build failed: boom",
            },
        );
        // No refresh META element (the watchdog script may still name the
        // selector, so match the actual tag, not the bare string).
        assert!(
            !html.contains(r#"<meta http-equiv="refresh""#),
            "no refresh meta in error state"
        );
        assert!(html.contains("build failed: boom"));
        assert!(html.contains("#f26d6d"), "error accent");
    }

    /// Two queue files with one parsed name AND priority get two pages,
    /// and `--queue` reaches each by its file stem — a name that means
    /// one file still works, a name that means two is refused with
    /// the stems (a-queued-plan-has-a-page).
    #[tokio::test]
    async fn duplicate_queue_entries_get_distinct_pages_and_targets() {
        let repo = tempfile::tempdir().unwrap();
        let p = repo.path();
        std::fs::create_dir_all(p.join(".clank/queue")).unwrap();
        std::fs::write(p.join(".clank/queue/foo.md"), "# bare foo").unwrap();
        std::fs::write(p.join(".clank/queue/999-foo.md"), "# prefixed foo").unwrap();
        std::fs::write(p.join(".clank/queue/200-bar.md"), "# bar").unwrap();
        let out = p.join(".clank/html");
        let entries = write_queue_pages(p, &out).unwrap();
        assert_eq!(entries.len(), 3);
        let bare = std::fs::read_to_string(out.join("queue/foo.html")).unwrap();
        let prefixed = std::fs::read_to_string(out.join("queue/999-foo.html")).unwrap();
        assert!(bare.contains("bare foo") && !bare.contains("prefixed foo"));
        assert!(prefixed.contains("prefixed foo") && !prefixed.contains("bare foo"));

        let open = |queue: &str| crate::cli::HtmlOpenArgs {
            plan: None,
            commit: None,
            queue: Some(queue.to_string()),
            stash: None,
            print: false,
        };
        async fn target(
            p: &Path,
            out: &Path,
            args: crate::cli::HtmlOpenArgs,
        ) -> anyhow::Result<std::path::PathBuf> {
            resolve_open_target_path(p, "r", out, &args).await
        }
        assert_eq!(
            target(p, &out, open("999-foo")).await.unwrap(),
            out.join("queue/999-foo.html")
        );
        assert_eq!(
            target(p, &out, open("foo")).await.unwrap(),
            out.join("queue/foo.html"),
            "an exact stem"
        );
        assert_eq!(
            target(p, &out, open("bar")).await.unwrap(),
            out.join("queue/200-bar.html"),
            "a name that means one file"
        );
        std::fs::remove_file(p.join(".clank/queue/foo.md")).unwrap();
        std::fs::write(p.join(".clank/queue/100-foo.md"), "# third foo").unwrap();
        let err = target(p, &out, open("foo")).await.unwrap_err().to_string();
        assert!(
            err.contains("100-foo") && err.contains("999-foo"),
            "ambiguity names the stems: {err}"
        );
        assert!(target(p, &out, open("nope")).await.is_err());
    }

    #[test]
    fn render_queue_page_shows_name_priority_and_body() {
        let html = render_queue_page(
            "my-idea",
            250,
            "# my-idea\n\nDo the thing because reasons.\n",
        );
        assert!(html.contains("my-idea"));
        assert!(html.contains("queued · priority 250"));
        assert!(html.contains("Do the thing because reasons."));
        assert!(html.contains("../index.html"), "crumb back to the timeline");
    }

    #[test]
    fn render_stash_page_shows_commits_and_body() {
        let html = render_stash_page(
            "parked",
            Some("dep"),
            &[("abc1234".into(), "[parked] intro".into())],
            "# parked\n\nwhy it exists\n",
        );
        assert!(html.contains("stashed · 1 commit(s) · waiting on dep"));
        assert!(html.contains("abc1234") && html.contains("[parked] intro"));
        assert!(html.contains("why it exists"));
        assert!(html.contains("../index.html"), "crumb back");
    }

    #[test]
    fn render_index_stash_block_sits_above_the_queue_block() {
        use crate::cli::queue::QueueEntry;
        use crate::cli::stash::StashRecord;
        let status = crate::cli::status_tui::fixtures::snap(None, vec![]);
        let empty_events: Vec<LogEvent> = Vec::new();
        let reviews = BTreeMap::new();
        let subjects = BTreeMap::new();
        let stash = vec![(
            "parked".to_string(),
            StashRecord {
                shas: vec!["a".repeat(40)],
                git_ref: "refs/clank/stash/parked".into(),
                waiting_for: None,
            },
        )];
        let queue = vec![QueueEntry {
            priority: 500,
            name: "queued-idea".into(),
            path: "/x/.clank/queue/500-queued-idea.md".into(),
        }];
        let html = render_index(
            &IndexHeader::of(&status),
            &stash,
            &queue,
            &empty_events,
            &reviews,
            &subjects,
            None,
        );
        assert!(html.contains("stash/parked.html"), "stash item links");
        let s_pos = html.find("stash/parked.html").unwrap();
        let q_pos = html.find("queue/500-queued-idea.html").unwrap();
        assert!(s_pos < q_pos, "STASH block above QUEUE block");

        // Empty stash: no block.
        let html = render_index(
            &IndexHeader::of(&status),
            &[],
            &queue,
            &empty_events,
            &reviews,
            &subjects,
            None,
        );
        assert!(!html.contains("class=\"stash\""), "no empty stash block");
    }

    #[test]
    fn render_index_queue_block_lists_by_priority_and_hides_when_empty() {
        use crate::cli::queue::QueueEntry;
        let status = crate::cli::status_tui::fixtures::snap(None, vec![]);
        let empty_events: Vec<LogEvent> = Vec::new();
        let reviews = BTreeMap::new();
        let subjects = BTreeMap::new();

        // Non-empty queue: a QUEUE block with per-item links, priority order.
        let queue = vec![
            QueueEntry {
                priority: 100,
                name: "urgent-fix".into(),
                path: "/x/.clank/queue/100-urgent-fix.md".into(),
            },
            QueueEntry {
                priority: 800,
                name: "later-idea".into(),
                path: "/x/.clank/queue/800-later-idea.md".into(),
            },
        ];
        let html = render_index(
            &IndexHeader::of(&status),
            &[],
            &queue,
            &empty_events,
            &reviews,
            &subjects,
            None,
        );
        assert!(
            html.contains("queue/100-urgent-fix.html"),
            "item links to its page"
        );
        assert!(html.contains("queue/800-later-idea.html"));
        assert!(
            html.contains("100") && html.contains("800"),
            "priorities shown"
        );
        let a = html.find("urgent-fix").unwrap();
        let b = html.find("later-idea").unwrap();
        assert!(a < b, "priority order (lower NNN first)");

        // Empty queue: the block is omitted entirely (no empty header).
        let html = render_index(
            &IndexHeader::of(&status),
            &[],
            &[],
            &empty_events,
            &reviews,
            &subjects,
            None,
        );
        assert!(!html.contains("class=\"queue\""), "no empty queue block");
    }

    #[test]
    fn target_rel_url_is_relative_to_the_html_root() {
        let out = Path::new("/x/.clank/html");
        assert_eq!(
            target_rel_url(out, Path::new("/x/.clank/html/commit/abc.html")),
            "commit/abc.html"
        );
        assert_eq!(
            target_rel_url(out, Path::new("/x/.clank/html/plan/foo.html")),
            "plan/foo.html"
        );
    }

    #[test]
    fn loading_page_writes_even_when_html_dir_is_absent() {
        // First-ever `clank html open`: the html dir doesn't exist yet, and
        // the loading page is written BEFORE build_site creates it. The page
        // must still land on disk (else the browser opens a 404). codex 825cb42.
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("does/not/exist/yet");
        let path = out.join("_loading.html");
        let lp = LoadingPage::new(path.clone(), "commit/x.html".into(), "commit x".into());
        assert!(path.exists(), "loading page written despite missing dir");
        lp.set_total(4);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("0 / 4 pages")
        );
    }

    #[test]
    fn loading_page_throttles_rewrites_to_once_per_second() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_loading.html");
        let lp = LoadingPage::new(path.clone(), "commit/x.html".into(), "commit x".into());
        lp.set_total(10);
        let t0 = std::time::Instant::now();
        // First tick just under 1s after the set_total write → throttled (no
        // rewrite), so the file still shows 0.
        lp.tick_at(t0);
        lp.tick_at(t0 + std::time::Duration::from_millis(500));
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            body.contains("0 / 10 pages"),
            "throttled: still 0; got count line"
        );
        // A tick past 1s rewrites with the accumulated count (3 so far).
        lp.tick_at(t0 + std::time::Duration::from_secs(1));
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("3 / 10 pages"), "rewrote after 1s: {body}");
    }

    #[test]
    fn css_defines_light_default_and_dark_via_media_and_data_theme() {
        let css = css();
        // Light is the default :root.
        assert!(css.contains("color-scheme: light;"), "light default");
        assert!(css.contains("#fbfbf9"), "light bg present");
        // Dark applies via BOTH the system-preference media query (the
        // reliable auto-default) and the manual [data-theme="dark"] override.
        assert!(css.contains("@media (prefers-color-scheme: dark)"));
        assert!(css.contains(r#":root:not([data-theme="light"])"#));
        assert!(css.contains(r#":root[data-theme="dark"]"#));
        // Single-sourced from DARK_VARS → the dark palette appears in BOTH
        // dark selectors (so they can never drift).
        assert_eq!(
            css.matches("--bg:#0b0b0d").count(),
            2,
            "dark bg injected into both dark selectors"
        );
    }

    /// A page built by an older builder is STALE, which is the only
    /// thing that reaches pages already on disk: `build_site` rewrites
    /// missing pages and the top ten commits, so without a version
    /// bump a plan page generated before this change keeps the markup
    /// it was built with — `javascript:` destinations included (codex
    /// on 2709ac1).
    #[test]
    fn a_page_from_an_older_builder_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let page = |version: &str| {
            std::fs::write(
                dir.path().join("index.html"),
                format!(
                    "<meta name=\"clank:builder-version\" content=\"{version}\">\n\
                     <meta name=\"clank:last-built-sha\" content=\"abc1230\">\n"
                ),
            )
            .unwrap();
            read_prior_build(dir.path())
        };
        for old in ["1", "2", "3", "4"] {
            assert!(
                matches!(page(old), PriorBuild::Stale),
                "a page built by version {old} must be rewritten"
            );
        }
        assert!(
            matches!(page(BUILDER_VERSION), PriorBuild::Fresh { .. }),
            "our own version is not stale"
        );
    }

    #[test]
    fn theme_chrome_injects_early_script_and_toggle() {
        let mut out = String::new();
        write_doc_open_with_meta(&mut out, "t", ".", "");
        // The early theme script is SYNCHRONOUS and in <head> BEFORE <body>
        // (flash-free), and reads localStorage.
        let head_end = out.find("</head>").expect("head closes");
        let script = out
            .find("localStorage.getItem('clank-theme')")
            .expect("early theme script present");
        assert!(script < head_end, "early script must be inside <head>");
        // The toggle button is emitted after <body> opens.
        let body = out.find("<body>").expect("body opens");
        let btn = out.find(r#"class="theme-toggle""#).expect("toggle present");
        assert!(btn > body, "toggle after <body>");
    }

    /// What may become an `href`. pulldown-cmark escapes a
    /// destination for the attribute it lands in and says nothing
    /// about what it MEANS, so this is the only thing standing
    /// between a markdown link and script execution in the remote's
    /// authenticated origin (codex on b83432b).
    /// An image nests inside a link, so a rejected link and an
    /// accepted image are two tags whose ends must not be confused.
    /// Counting dropped starts let the image's end be eaten by the
    /// link around it, and the link's visible words slid into the
    /// image's alt text (codex on 2709ac1).
    #[test]
    fn a_rejected_link_around_an_accepted_image_keeps_both_straight() {
        let html = render_markdown(
            "[![icon](https://example.com/i.png) IMPORTANT WORDS](javascript:alert(1)) after",
        );
        assert!(
            html.contains("IMPORTANT WORDS") && !html.contains("alt=\"icon IMPORTANT WORDS\""),
            "the link's words stay visible, not folded into the alt: {html}"
        );
        assert!(
            html.contains("<img src=\"https://example.com/i.png\" alt=\"icon\""),
            "the safe image survives with its own alt: {html}"
        );
        assert!(
            !html.contains("javascript:") && !html.contains("</a>"),
            "and the unsafe link leaves no tag behind: {html}"
        );

        // The other order: a safe link around an unsafe image.
        let html = render_markdown("[![x](javascript:alert(1)) words](https://example.com)");
        assert!(
            html.contains("<a href=\"https://example.com\">") && html.contains("words"),
            "the safe link survives: {html}"
        );
        assert!(!html.contains("<img"), "the unsafe image does not: {html}");
    }

    #[test]
    fn only_a_safe_scheme_survives_as_a_destination() {
        for ok in [
            "https://example.com/a?b=1#c",
            "http://example.com",
            "HTTPS://EXAMPLE.COM",
            "mailto:someone@example.com",
            "./plan/foo.html",
            "commit/abc1230.html",
            "#a-fragment",
            "",
            // A colon that is not a scheme: it comes after the path
            // has already begun.
            "./odd:name.html",
            "?q=a:b",
        ] {
            assert!(safe_destination(ok), "{ok:?} should be a link");
        }
        for bad in [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            // Obfuscation gains nothing against an allow-list: these
            // are not `javascript`, and they are not `https` either.
            "java\tscript:alert(1)",
            "java\nscript:alert(1)",
            "  javascript:alert(1)",
            "jav\u{0}ascript:alert(1)",
            "data:text/html;base64,PHNjcmlwdD4=",
            "data:image/png;base64,iVBOR",
            "vbscript:msgbox(1)",
            "file:///etc/passwd",
        ] {
            assert!(!safe_destination(bad), "{bad:?} must not be a link");
        }
    }

    /// The rendered output, end to end: an unsafe destination keeps
    /// its words and loses its tag, and raw HTML is shown rather than
    /// obeyed or silently unwrapped.
    #[test]
    fn unsafe_markdown_renders_as_words() {
        let html = render_markdown("[open me](javascript:alert%281%29) and [ok](https://e.com)");
        assert!(
            !html.contains("javascript:"),
            "no executable destination survives: {html}"
        );
        assert!(html.contains("open me"), "the words stay: {html}");
        assert!(
            !html.contains("<a href=\"\""),
            "and not as a link to this page: {html}"
        );
        assert!(
            html.contains("<a href=\"https://e.com\">ok</a>"),
            "a safe link is untouched: {html}"
        );

        let html = render_markdown("![x](javascript:alert(1))");
        assert!(!html.contains("<img"), "no image either: {html}");

        // Dropping the raw-HTML events kept their TEXT, so a script
        // tag came out as the words `alert(1)`. Escaping shows the
        // source, which is what a transcript must do.
        let html = render_markdown("a <div>literal</div> tag and <script>alert(1)</script>");
        assert!(
            html.contains("&lt;div&gt;") && html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "raw HTML is shown as its source: {html}"
        );
        assert!(
            !html.contains("<div>") && !html.contains("<script>"),
            "and never as markup: {html}"
        );
    }

    #[test]
    fn render_markdown_lines_keeps_each_line_and_still_escapes() {
        let md = "(1) one\n(2) two\n(3) say <script>alert(1)</script>";
        let lines = render_markdown_lines(md);
        assert_eq!(lines.matches("<br />").count(), 2, "{lines}");
        assert!(
            lines.contains("&lt;script&gt;") && !lines.contains("<script>"),
            "{lines}"
        );
        assert!(
            !render_markdown("(1) one\n(2) two").contains("<br"),
            "plain prose is unchanged"
        );
    }

    #[test]
    fn render_markdown_highlights_fenced_block() {
        let md = "\n```rust\nfn main() {}\n```\n";
        let html = render_markdown(md);
        assert!(
            html.contains("<pre><code class=\"hl\">"),
            "expected highlighted code wrapper; got: {html}"
        );
        assert!(
            html.contains("class=\"hl-"),
            "expected syntect hl- token classes; got: {html}"
        );
    }

    #[test]
    fn render_markdown_untyped_fence_is_plain_safe() {
        let md = "\n```\n<div>raw</div>\n```\n";
        let html = render_markdown(md);
        assert!(
            html.contains("<pre><code class=\"hl\">"),
            "untyped fences still go through the highlight wrapper; got: {html}"
        );
        // No raw HTML passthrough — the <div> is escaped.
        assert!(
            html.contains("&lt;div&gt;"),
            "raw HTML inside untyped fence must be escaped; got: {html}"
        );
        assert!(
            !html.contains("<div>raw</div>"),
            "raw HTML must not pass through; got: {html}"
        );
    }

    #[test]
    fn render_markdown_html_filter_still_runs() {
        // Regression guard for the inline-HTML stripper that
        // already filtered <script> etc out of non-fenced
        // markdown. The new event walker must preserve this.
        let md = "<script>alert(1)</script>\n\nhello";
        let html = render_markdown(md);
        assert!(
            !html.contains("<script>"),
            "raw <script> must be stripped from non-code markdown; got: {html}"
        );
        assert!(
            html.contains("hello"),
            "regular markdown content must still render; got: {html}"
        );
    }

    #[test]
    fn render_markdown_unknown_lang_falls_back_to_plain_text() {
        let md = "\n```not-a-real-lang\nsome content <here>\n```\n";
        let html = render_markdown(md);
        // Plain-text fallback still escapes.
        assert!(html.contains("&lt;here&gt;"), "got: {html}");
        assert!(
            html.contains("<pre><code class=\"hl\">"),
            "wrapper still applied; got: {html}"
        );
    }

    #[test]
    fn math_in_every_delimiter_renders_to_mathml() {
        let html = render_markdown(r"$x^2$ and $$y$$ and \(a_1\) and \[b\]");
        assert_eq!(html.matches("<math").count(), 4, "{html}");
        assert_eq!(
            html.matches("<span class=\"math-block\"><math display=\"block\">")
                .count(),
            2,
            "display math sits in the block that scrolls: {html}"
        );
        assert!(
            html.contains("<msub><mi>a</mi><mn>1</mn></msub>"),
            "`\\(` math is converted, not shown: {html}"
        );
        assert!(!html.contains(r"\("), "{html}");
        assert!(
            html.contains("</msub></math> and <span"),
            "the prose after `\\)` stays: {html}"
        );
    }

    /// `\\(` is an escaped backslash and then a `(`: CommonMark text, the
    /// same characters a parser that only sees the text events would
    /// take for a `\(` delimiter.
    #[test]
    fn an_escaped_backslash_opens_no_math() {
        let html = render_markdown(r"a \\(x\\) and \\[y\\] b");
        assert!(!html.contains("<math"), "{html}");
        assert!(html.contains(r"a \(x\) and \[y\] b"), "{html}");

        let html = render_markdown(r"a \\(x\) b");
        assert!(!html.contains("<math"), "{html}");
        assert!(html.contains(r"a \(x) b"), "{html}");

        let html = render_markdown("plain (x) and [y] stay prose");
        assert!(!html.contains("<math"), "{html}");
    }

    /// Markdown escapes inside `\(…\)` are TeX, not markdown: `\{` must
    /// reach the converter as `\{`, and `\\` as a row break.
    #[test]
    fn bracket_math_keeps_the_tex_escapes_markdown_would_eat() {
        let html = render_markdown(r"\(\{a\}\)");
        assert!(html.contains("<mo stretchy=\"false\">{</mo>"), "{html}");

        let quoted =
            render_markdown("> \\[\n> \\begin{aligned} a &= b \\\\ c &= d \\end{aligned}\n> \\]");
        assert_eq!(quoted.matches("<mtr>").count(), 2, "{quoted}");
        assert!(!quoted.contains("math-src"), "{quoted}");
    }

    #[test]
    fn math_in_a_table_cell_renders() {
        let html = render_markdown("| a |\n|---|\n| \\(x\\) | \n");
        assert!(html.contains("<td><math><mi>x</mi></math></td>"), "{html}");
    }

    #[test]
    fn code_never_renders_math() {
        for md in [
            "a `$x$` and `\\(y\\)` b",
            "```\n$x$ and \\(y\\) and \\[z\\] and $$w$$\n```",
            "```rust\n$x$ and \\(y\\)\n```",
            "para\n\n    $x$ and \\(y\\) and \\[z\\]\n",
        ] {
            let html = render_markdown(md);
            assert!(!html.contains("<math"), "{md:?}: {html}");
            assert!(html.contains("$x"), "{md:?}: {html}");
            assert!(html.contains(r"y\"), "{md:?}: {html}");
        }
    }

    #[test]
    fn currency_stays_text() {
        for md in [
            "It costs $5 and $10.",
            "between $5 and $10, or $20",
            "from $5-$10 a month",
            "$5/$10",
        ] {
            let html = render_markdown(md);
            assert!(!html.contains("<math"), "{md:?}: {html}");
            assert!(html.contains(md), "{md:?}: {html}");
        }
    }

    /// A rejected formula shows exactly what was written, delimiters and
    /// all, as escaped code; display math as a block.
    #[test]
    fn rejected_tex_falls_back_to_its_source() {
        for (md, shown) in [
            (
                r"$\nope{<b>}$",
                r#"<code class="math-src">$\nope{&lt;b&gt;}$</code>"#,
            ),
            (
                r"\(\nope{x}\)",
                r#"<code class="math-src">\(\nope{x}\)</code>"#,
            ),
            (
                r"$$\nope$$",
                r#"<code class="math-src math-block">$$\nope$$</code>"#,
            ),
            (
                r"\[\nope\]",
                r#"<code class="math-src math-block">\[\nope\]</code>"#,
            ),
        ] {
            let html = render_markdown(md);
            assert!(html.contains(shown), "{md:?}: {html}");
            assert!(!html.contains("<math"), "{md:?}: {html}");
        }
    }

    /// Characters from the TeX that land in the MathML are escaped, so
    /// no formula closes the `<math>` or opens an element of its own.
    #[test]
    fn tex_never_yields_live_markup() {
        for md in [
            r"$\text{<script>alert(1)</script>}$",
            r"$\text{</math><img src=x onerror=alert(1)>}$",
            r"$\mathrm{</math><script>alert(1)</script>}$",
            r"\(\text{</math> <b>}\)",
            r"$\operatorname{<script>}$",
            r"$a<b>c$",
            r#"$\text{" onclick="alert(1)}$"#,
        ] {
            let html = render_markdown(md);
            assert!(html.contains("<math>"), "{md:?} renders: {html}");
            for live in ["<script", "<img", "<b>", "\" onclick"] {
                assert!(!html.contains(live), "{md:?}: {html}");
            }
            assert_eq!(html.matches("<math").count(), 1, "{md:?}: {html}");
            assert_eq!(html.matches("</math>").count(), 1, "{md:?}: {html}");
        }
    }

    /// `\href` and `\url` are links in math-core. Only an allowed
    /// destination stays a link; anything else falls back to the source.
    #[test]
    fn a_tex_link_is_never_a_script_link() {
        for md in [
            r"$\text{\href{javascript:alert(1)}{x}}$",
            r"$\text{\href{JaVaScRiPt:alert(1)}{x}}$",
            r"$\text{\url{javascript:alert(1)}}$",
            r"$\text{\href{ javascript:alert(1)}{x}}$",
            "$\\text{\\href{java\tscript:alert(1)}{x}}$",
            r"$\text{\href{data:text/html,<script>alert(1)</script>}{x}}$",
        ] {
            let html = render_markdown(md);
            assert!(!html.contains("<a "), "{md:?}: {html}");
            assert!(html.contains("<code class=\"math-src\">"), "{md:?}: {html}");
        }
        let html = render_markdown(r"$\text{\href{https://example.com}{x}}$");
        assert!(
            html.contains(r#"<a href="https://example.com">x</a>"#),
            "{html}"
        );
    }

    /// The raw-markup commands some TeX renderers offer are not commands
    /// here: each is refused and its source shown.
    #[test]
    fn tex_raw_markup_commands_fall_back() {
        for md in [
            r"$\htmlStyle{color:red}{x}$",
            r"$\htmlClass{x}{y}$",
            r"$\htmlId{x}{y}$",
            r"$\htmlData{x=y}{z}$",
            r"$\class{x}{y}$",
            r"$\style{color:red}{y}$",
            r"$\cssId{x}{y}$",
            r"$\includegraphics{x.png}$",
        ] {
            let html = render_markdown(md);
            assert!(!html.contains("<math"), "{md:?}: {html}");
            assert!(html.contains("<code class=\"math-src\">"), "{md:?}: {html}");
        }
    }

    /// Markdown never reads inside a formula: `*`, `_`, backticks and
    /// link syntax between `\(` and `\)` are TeX.
    #[test]
    fn markdown_never_reads_inside_bracket_math() {
        for (md, inner) in [
            (r"\(a^{*} + b^{*}\)", "<msup>"),
            (r"\[a^{*} + b^{*}\]", "<msup>"),
            (r"\(a_1 + b_2\)", "<msub>"),
            (r"\(x_a + y_a\)", "<msub>"),
            (r"\(f[x](y)\)", "<mi>f</mi>"),
            (r"\(\text{`a` and `b`}\)", "<mtext>"),
        ] {
            let html = render_markdown(md);
            assert!(html.contains("<math"), "{md:?}: {html}");
            assert!(html.contains(inner), "{md:?}: {html}");
            for markdown in ["<em>", "<a ", "<code"] {
                assert!(!html.contains(markdown), "{md:?}: {html}");
            }
        }
    }

    /// The fallback shows the bytes that were written, not what markdown
    /// would have decoded them to.
    #[test]
    fn the_fallback_is_the_source_bytes() {
        for source in [
            r"\(\nope{&amp;}\)",
            r"\[\nope{&amp;}\]",
            r"$\nope{&amp;}$",
            r"$$\nope{&amp;}$$",
            r"\(\nope{*a* `b`}\)",
        ] {
            let html = render_markdown(source);
            assert!(html.contains(&esc(source)), "{source:?}: {html}");
        }
    }

    /// A display formula's continuation lines lose exactly their
    /// container prefix: none of `>` reaches the TeX, and nothing the
    /// parse put there is read as markdown.
    #[test]
    fn container_prefixes_never_reach_the_tex() {
        for md in [
            "> \\[a *b\n> c* d\\]",
            "- \\[\n  a *b\n  c* d\n  \\]",
            "> - \\[a *b\n>   c* d\n>   \\]",
        ] {
            let html = render_markdown(md);
            assert!(html.contains("<math display=\"block\">"), "{md:?}: {html}");
            assert!(!html.contains("<em>"), "{md:?}: {html}");
            assert!(!html.contains("&gt;"), "{md:?}: {html}");
        }
        let html = render_markdown("> \\[\\nope{a\n> b}\\]");
        assert!(
            html.contains(&esc("\\[\\nope{a\nb}\\]")),
            "the fallback keeps the line, drops the prefix: {html}"
        );
    }

    /// Whichever starts first wins, as between code spans and links: a
    /// formula never opens inside a code span, a link destination, an
    /// image or an autolink.
    #[test]
    fn a_formula_never_opens_inside_other_syntax() {
        for (md, shown) in [
            (r"`a \(` b \)", r"<code>a \(</code> b )"),
            (r"[t](\(x\))", r#"<a href="(x)">t</a>"#),
            (r"![\(x\)](y)", r#"alt="(x)""#),
            (r"<http://a/\(x\)>", r"http://a/\(x\)</a>"),
        ] {
            let html = render_markdown(md);
            assert!(html.contains(shown), "{md:?}: {html}");
            assert!(!html.contains("<math"), "{md:?}: {html}");
        }
    }

    /// The first parse can see a code span the second one does not, so a
    /// later `\(` it left unexcluded can land inside a code span once the
    /// formula before it is shielded. That token goes back to its source.
    #[test]
    fn a_token_the_second_parse_puts_in_code_is_its_source_again() {
        let html = render_markdown(r"\(a `\) b `\(x\)`");
        assert!(html.contains(r"<code>\(x\)</code>"), "{html}");
        assert!(
            !html.contains(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)),
            "no token reaches the page: {html}"
        );
    }

    /// Inside a formula `\` and the next character are one TeX token,
    /// so the row break `\\` before a `]` does not end `\[`.
    #[test]
    fn a_tex_row_break_never_closes_a_formula() {
        let html = render_markdown(r"\[a \\]b\]");
        assert_eq!(html.matches("<math").count(), 1, "{html}");
        assert!(html.contains("<mi>b</mi></math>"), "{html}");
    }

    /// A line whose content start the parse does not reveal — here the
    /// break inside a link's text, followed by the link's end — is one
    /// no formula crosses, rather than one whose prefix is guessed.
    #[test]
    fn a_formula_never_crosses_a_line_the_parse_cannot_place() {
        let html = render_markdown("\\[ [a\n](x) \\]");
        assert!(!html.contains("<math"), "{html}");
        assert!(html.contains("<a href=\"x\">a"), "{html}");
    }

    /// The token that stands in for a formula cannot be forged by text
    /// that already holds its characters.
    #[test]
    fn source_text_cannot_forge_a_formula_token() {
        let md = "\u{E000}0\u{E000} and \\(x\\)";
        let html = render_markdown(md);
        assert!(html.contains("\u{E000}0\u{E000} and <math>"), "{html}");
        assert_eq!(html.matches("<math").count(), 1, "{html}");
    }

    #[test]
    fn a_tex_label_cannot_take_a_page_id() {
        let html = render_markdown(r"$$\begin{equation}x\label{composer}\end{equation}$$");
        assert!(html.contains("id=\"math-composer\""), "{html}");
        assert!(!html.contains("id=\"composer\""), "{html}");
    }
}

/// The generated site's scripts, read as a browser will read them.
///
/// `html.rs` emits inline JS into every page it writes, from this
/// binary, into the same browsers as the remote's pages — and a
/// SyntaxError among them blanks those pages with the same silence:
/// the site builds, the file holds every string a grep looks for, and
/// nothing runs (ruthless on 9473655).
#[cfg(test)]
mod script_tests {
    use super::*;
    use crate::cli::js_guard::{parse_js, script_tags};

    /// Every script this module writes, named, and taken from what the
    /// renderers COMPOSE rather than from the constants they compose.
    ///
    /// The difference is the fault: `THEME_HEAD_SCRIPT` carries its own
    /// `<script>` tags, the footer block is two constants concatenated
    /// inside one tag that neither of them contains, and the loading
    /// page's watchdog reaches the page through `format!` — where
    /// `{{`/`}}` are Rust escapes, so the shipped text is not the
    /// literal in the source. A fragment that parses alone and not
    /// together is the shape that shipped last time.
    fn site_scripts() -> Vec<(&'static str, String)> {
        let mut docs: Vec<(&'static str, String)> = Vec::new();

        // Both document-opening paths: they emit the head script
        // separately, so covering one says nothing about the other.
        let mut with_meta = String::new();
        write_doc_open_with_meta(&mut with_meta, "t", ".", "");
        write_doc_close(&mut with_meta);
        docs.push(("write_doc_open_with_meta", with_meta));

        let mut plain = String::new();
        write_doc_open(&mut plain, "t", ".");
        write_doc_close(&mut plain);
        docs.push(("write_doc_open", plain));

        // Every state, because the refresh directive and the accent
        // differ per state and each one is a page that ships.
        for (name, state) in [
            ("loading:preparing", LoadingState::Preparing),
            (
                "loading:building",
                LoadingState::Building { done: 1, total: 3 },
            ),
            ("loading:done", LoadingState::Done { url: "a/b.html" }),
            ("loading:error", LoadingState::Error { message: "boom" }),
        ] {
            docs.push((name, render_loading_page("label", state)));
        }

        let mut out = Vec::new();
        for (name, html) in &docs {
            for tag in script_tags(html) {
                // The site's pages have no nonce, no `src` and no
                // module: every block is one this module wrote inline,
                // as a classic script. A shape nobody decided about
                // fails rather than being skipped — the same rule the
                // remote's inventory keeps.
                assert!(
                    tag.attrs.is_empty(),
                    "{name}: a script tag nobody decided about: <script {}>",
                    tag.attrs
                );
                out.push((*name, tag.body.to_string()));
            }
        }
        out
    }

    #[test]
    fn the_sites_scripts_parse() {
        let scripts = site_scripts();
        // Named and counted, so a renderer that stops emitting a
        // script — or an extraction that silently finds none — is a
        // failure rather than a test that quietly checks less.
        for wanted in [
            "write_doc_open_with_meta",
            "write_doc_open",
            "loading:preparing",
            "loading:building",
            "loading:done",
            "loading:error",
        ] {
            let found = scripts
                .iter()
                .filter(|(name, body)| *name == wanted && !body.trim().is_empty())
                .count();
            assert!(found > 0, "{wanted} ships a script and must be checked");
        }
        // Both doc-open paths emit the head script AND the footer
        // block; one tag would mean the composition went unread.
        for doc in ["write_doc_open_with_meta", "write_doc_open"] {
            assert_eq!(
                scripts.iter().filter(|(name, _)| *name == doc).count(),
                2,
                "{doc}: the head script and the footer block are both scripts"
            );
        }

        for (name, script) in &scripts {
            if let Err(e) = parse_js(script) {
                panic!("{name} does not parse: {e}");
            }
        }
    }

    /// The composed footer block is the one that can break without any
    /// single constant being wrong: two IIFEs concatenated into one
    /// tag share a scope, so a name each declares at top level
    /// collides only once they are joined.
    #[test]
    fn the_footer_block_is_checked_as_composed() {
        let mut out = String::new();
        write_doc_close(&mut out);
        let tags = script_tags(&out);
        assert_eq!(tags.len(), 1, "the footer is one tag holding both pieces");
        let composed = tags[0].body;
        assert!(
            composed.contains("data-iso") && composed.contains("theme-toggle"),
            "both pieces reach the page through this one tag"
        );
        assert!(parse_js(composed).is_ok());

        // The fault this shape invites, shown to fail: each half parses
        // alone, and together they redeclare. A guard reading the
        // constants piecewise passes both halves and ships the break.
        let (a, b) = ("var r = 1;", "let r = 2;");
        assert!(parse_js(a).is_ok() && parse_js(b).is_ok());
        assert!(
            parse_js(&format!("{a}{b}")).is_err(),
            "a collision that only exists once the pieces are joined must fail"
        );
    }
}
