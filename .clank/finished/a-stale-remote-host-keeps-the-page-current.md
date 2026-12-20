# a-stale-remote-host-keeps-the-page-current
# A stale clank kept up for its remote keeps the remote page current

## The complaint

The user's remote page for ~/docs/quantum showed, as the current plan,
one that had finished long before, and its newest commit was about two
hours old. The repo had moved on: the new plan
external-primitive-reductions-and-solver-red-team was introduced at
11:28.

## What is known

- quantum's `.clank/html/index.html` and `events.json` were last written
  at 11:17:56 on 2026-12-20. A new clank was installed at 11:17:55
  (~/.cargo/bin/clank mtime). Nothing rewrote them after that, although
  commits landed at 11:28.
- A TUI hosting a remote is kept up after an install (`Pass::Held`). It
  is then stale, and `refusal_notice` (status_tui/mod.rs ~3235) says
  "Until it is restarted it changes nothing, except that what a person
  says or stops from its remote still reaches the agents."
- The page's state comes from `BridgeInstance::observe`
  (web/bridge_instance.rs ~573). It runs from the TUI's snapshot rebuild
  (status_tui/mod.rs ~5964), which also requests the site rebuild
  (`SiteBuilder`, web/mod.rs ~396 → `html::generate`).
- Not yet known: which step stops in a stale process.
  - Candidates:
    - the snapshot rebuild fails on a write permit (a fold, ledger or
      state write somewhere on the status path), so `apply_refresh`
      keeps the old snapshot;
    - `html::generate` fails on a refused write;
    - the git or keeper watchers stop.
  - Rule each candidate in or out from code and an in-process test;
    don't assume. Also explain why the page's commits could be older
    than this install (an earlier install's host?).

## Diagnosis

Ruled out: the snapshot rebuild and `html::generate` do not fail on a
stale build. Driven in-process under a replaced authority, both return
`Ok` with the new HEAD. The git watcher takes no permit.

The step that stops is the TUI loop's flush, and the cause is the
refusal counter:

- A read on the status path went through the write door.
  `StatusSnapshot::from_state` → `fork::list_forks` → `fork::main_repo_root`
  → `git_plumbing::worktree_list_porcelain` → `git_plumbing::output`, which
  takes `upgrade::writing()`. On a replaced build that permit is refused
  and counted, and `list_forks(..).unwrap_or_default()` swallows the
  error. The snapshot builds without its forks. `html::generate` builds a
  snapshot too, so each site build counts one refusal on the
  `SiteBuilder` thread. The pane worker counts one more on every batch
  (`upgrade::writing()` used as a probe).
- The loop reads the counter at the top of a turn and compares it after
  its blocking receive, so a refusal from any thread while it is idle
  counts as "something asked this turn was refused". `refusal_notice`
  then mounts an error overlay.
- While an overlay is open, the loop renders it and `continue`s. The
  flush at the bottom never runs: no rebuild, no `remote.observe`, no
  feed status, no site build request. Remote say/stop are pumped above
  the overlay and keep working. Nobody is at the TUI to dismiss the
  overlay, so the page stays as it was at the last flush.

Evidence: an in-process probe, and the regression below. With the
permit put back on the worktree listing, the refresh mounts the notice.

Timestamps (inferred, not shown directly): the site files written at
11:17:56, one second after the 11:17:55 install, fit this sequence. The
install moved the TUI's inputs (its monitor retiring), so the TUI ran a
flush and asked for a site build. That build succeeded and wrote the
files, but its refused worktree listing landed while the loop was idle.
The next turn mounted the notice, and no flush ran again. The page
then showed the repo as it was just after 11:17: the last plan finished
before that, and the commits made before it. When the user looked about
two hours later, those commits were about two hours old. This repo was
not inspected.

## Design

- Reading is not writing. `worktree_list_porcelain` moves to `git_io`,
  as a read. No permit is taken and no refusal is counted, and a stale
  snapshot keeps its forks.
- Upkeep is not a refused action. `Authority::upkeep()` (and
  `upgrade::upkeep()`) returns `Option<Permit>`: a permit held as work in
  flight while current, and `None` on a replaced build, without counting
  a refusal. Stale processes get no new permit. It is used by work that a
  stale process skips rather than refuses: the pane worker's
  convergence, attachment pruning, the fold cache's checkpoint
  persist/prune and its deletion of an unreadable checkpoint, and the
  choice of where the site is built. Actions asked of the process still
  go through `writing()`, are refused and counted, and still mount the
  notice.
- Site: a host-private directory. The shared `.clank/html` holds the
  installed build's markup, style and builder version. A stale host
  writing it would overwrite a newer build's site, and each build's
  version marker would force the other's next build to be a full
  rebuild. A `Site` (web/mod.rs) is shared by the `SiteBuilder` and the
  page server (`RepoSession`). Each build asks the authority where to go:
  - While current, it goes to the shared directory under an upkeep
    permit.
  - Once replaced, it goes to a `tempfile` directory owned by this
    process and removed with it.
  The page server reads from the private directory once a build into it
  has finished, and from the shared one before that, so every page and
  its style come from one finished build. Building in memory was
  rejected: `build_site` writes many files incrementally, and serving
  them from memory would mean a second publication path to keep
  coherent. Cost: the first build after going stale is a full fold and
  render; later builds are incremental. Nothing about I10 changes. The
  site is still rebuilt only on the flush's observation.
- Regression, `status_tui::tests::a_stale_remote_host_keeps_its_page_current`:
  - The loop's flush is now `refresh_snapshot` (rebuild, log read,
    `apply_refresh`, observer). The test drives it with a real
    `BridgeInstance` as the observer, first while current, then after
    `Installed::replace` and a `Pass::Held`.
  - The new plan and commit reach the snapshot, the feed's status (with
    `upgrade.reach = input_only` and the badge) and the index the host
    serves.
  - The shared site and the fold cache are untouched by the stale host.
  - The refresh counts no refusal.
  - A queue add is still refused and still mounts the notice.
  - `the_loops_flush_is_the_refresh_its_remote_observes` pins the
    loop's call.

- The class, closed structurally. Two model errors made any stray
  refusal freeze the page:
  - **A refusal is attributed to the ask that met it.** The
    process-wide refusal counter (`Authority::refusals`) and the loop's
    `refused_before` diff around its blocking receive are gone.
    - A tokio task-local in `upgrade` records refusals. `clank tui` runs
      its loop under `upgrade::attributing`. The loop opens an
      `upgrade::asking()` guard (`Asked::begin`) just before the panel's
      receive, and reads it (`Asked::notice`) at the top of the next
      pass, before the flush. A turn that ends in `continue` is still
      said.
    - Only a permit refused on the loop's own task while that guard is
      open mounts the notice, across the task's awaits and thread
      hops. That covers what the person's key ran.
    - Refusals on any other thread or task are never the person's: the
      site builder, the pane worker, the bridge's tasks, `spawn`ed
      work. So are refusals in the loop's own flush.
    - `refusals()` had no other reader. Its tests now assert the
      attribution.
  - **An overlay no longer holds back the remote.** The turn's close
    (`close_turn`) and the coalesced flush (rebuild,
    `remote.observe`, which carries the feed and the site build) moved
    from the loop bottom to the top of every pass, right after the
    install pass. That is ahead of the overlay branch, whose `continue`
    used to skip them.
    - The overlay's own receive now also wakes for a refresh deferred
      by `REBUILD_MIN`.
    - An open overlay pauses only the panel's repaint.
    - I10 is unchanged: no timer was added, and the flush still runs
      only on a raised `refresh_pending`.
- Tests for the class:
  - `a_stale_tui_refuses_what_it_is_asked_and_says_so` (under
    `attributing`): refusals on another thread and another task while
    a turn is open mount nothing, and a refused toggle mounts the
    notice once.
  - `upgrade::a_refusal_is_the_persons_only_on_the_task_handling_their_ask`
    runs on a multi-thread runtime and covers awaits.
  - The pipeline test puts background refusals in the idle window,
    then refreshes, and checks the stale snapshot keeps its worktree
    fork.
  - Scan tests pin the loop's order: `the_loop_says_what_a_turn_refused`,
    `the_loops_flush_runs_under_an_overlay` and
    `the_loop_closes_every_turn_before_the_flush_and_the_overlay`.
  - The overlay's independence is checked through that source order,
    not by running the loop: the loop needs a terminal and zellij.

## Goal

A stale host keeps showing the repo as it is now. Reading is not
writing. The status snapshot, the page's feed and the html site keep
refreshing, and only actions stay refused (I10 and the upgrade
authority are unchanged).
- If the refresh path performs incidental writes (caches, ledgers,
  folds), a stale process skips or defers them. It must not fail the
  read.
- Keep the authority's rule: a stale process mutates nothing a current
  one owns. If the site files under .clank/html are a write the current
  build owns, decide deliberately. Either the stale host may still
  write its own served site, or it serves pages built in memory. Say
  which and why.
- The page keeps saying it is stale (the upgrade notice). Its content
  stays current.

## Acceptance

- An in-process test with a stale authority (the upgrade test fixtures,
  e.g. `Installed::current()` then `replace`) shows that a repo change
  after the install reaches:
  - the status snapshot;
  - the page's status payload;
  - the site index.
- A mutation that puts the failing step back fails the test.
- No new write permits are granted to a stale process beyond what the
  plan decides for the site.
- Targeted tests only: `cli::status_tui`, `cli::web`, `cli::html`,
  `upgrade`, and the module of every file touched (one filter per
  command). No binary-spawning tests.
