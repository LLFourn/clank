# a-failing-command-source-keeps-retrying
# A failing command source keeps retrying, with backoff

## Why

fs-war-room's `story` source (`clankstack-events`) was started while clankstack's `target/` was being
rebuilt. It failed to spawn three times in a row with ENOENT. At that point `wait.rs`'s command-source
loop reports it and parks:

    stopped 3 times in a row; its last run did not start: it failed to spawn (No such file or
    directory (os error 2)); not started again until it is restarted or its definition changes

The binary came back a minute later, but the source stayed stopped until a person restarted the
monitor. LLFourn: "We can't give up for good on an event thing."

Most reasons a producer fails go away by themselves: a rebuild in progress, a server not up yet, a
network blip, a port still held. Stopping for good turns a minute of downtime into silence that
lasts until someone notices. The cap exists so a producer that can't run doesn't spin. Backoff does
that job without giving up.

## Build

- In the command-source loop (`wait.rs`, around the `FAILURES_BEFORE_SURFACING` branch), replace
  "report `Stopped`, then wait only for stop or close" with "report, then wait for a backoff delay,
  stop, or close, then restart".
- **Delays.** Restarts before the cap stay immediate, as now. From the cap on, each further failure
  in the streak waits longer: 30s, then doubling, capped at 5m. Put the constants in
  `command_source.rs` next to `FAILURES_BEFORE_SURFACING`. A run that lasts `HEALTHY_RUN` still
  clears the streak, and with it the delay.
- **One report per streak.** The failure event (`report_failure`) still fires once, when the streak
  reaches the cap. Each retry does not fire it again. A long-dead producer pages once, not every
  five minutes.
- **Lifecycle.** While backing off the source is not `Stopped`. `clank status` and the TUI sources
  row say it is failing and when it retries, for example `failing: 4 times in a row; its last run
  …; retrying in 2m`. Add a lifecycle state if `Stopped { why }` can't say it truthfully. A running
  source after recovery shows `running` as usual.
- **Stop and close.** Ending a source (stop requested, owners closing, definition changed) still
  ends it at once, even in the middle of a backoff wait.
- **The surrounding loop.** Settling a run's process group, `unended`, and the drain cutoff are
  unchanged, and a backoff never starts a new run while the previous one is unsettled.
- **Wording.** Remove "not started again until it is restarted or its definition changes" everywhere
  it appears: the status text, the README or book on command sources, and the skill text in
  `setup_assets` if it says sources stop for good. Sweep for the belief that a source gives up, not
  only that wording. Report which hits you kept.
- **Scope.** This applies only to command sources: a producer process that ended or never launched.
  Every `kind: command` watch counts, including the voice sources, because `FAILURES_BEFORE_SURFACING`
  is read only by the command-source loop (`wait.rs`) and its status (`source_status.rs`). Every other
  recovery keeps its current rule, which waits on a causal change and never on a clock. That covers
  a timer occurrence whose durable write failed, a held ingest lease or event-log sidecar, a broken
  filesystem watch, a failed status refresh, a failed self-replacement, a deferred retirement, and
  the recovery episodes. None of them becomes a timed retry.

### This is a named exception to I10

The delay between retries is bounded, but the number of retries is not, so the backoff is a poll in
I10's terms. It is allowed for the same reason GitHub's poll is. A producer watches a world outside
clank (a binary being rebuilt, a server coming up, a network coming back), and no local event says
that world has changed. Rejected alternative: watching the producer's executable for changes. That
catches only the ENOENT case. A producer that exits because its server is down gives clank nothing
to watch.

- `docs/invariants.md` I10: the title and the "Today" line name two polls, GitHub and a command
  source's restart after its producer failed `FAILURES_BEFORE_SURFACING` times in a row (capped
  backoff, once-per-streak report). Remove the text saying a command source stops after the cap.
  Everything else in I10 is unchanged.
- `crates/cli/tests/it/timed_wait_boundary.rs`: add a residual for it beside `Residual::Github`, for
  example `Residual::Producer`, documented as the command-source restart backoff. Classify the new
  backoff wait as `Poll(Residual::Producer)`, and update the `Poll` doc that says "Allowed only for
  GitHub". The gate must fail if the new wait is left unclassified, or classified as anything other
  than this residual.

## Tests

- In-process, a producer that fails to spawn (a missing path) reaches the cap and reports exactly
  once. Make the path exist, advance the clock past the backoff, and it runs and its events are
  ingested. Use paused tokio time or the loop's clock seam, never real sleeps.
- The delays grow 30s, 60s, ... and stop at 5m, and a healthy run resets them. Test the function
  that computes them, and test that the loop uses it (mutate the call site too).
- A stop requested during a backoff wait ends the source promptly with no further spawn.
- The lifecycle during backoff is not `Stopped`, and its text names the retry.
- Mutation-check: put back the old "wait only for stop" body, and the recovery test must fail.

## Done when

It's merged on `master`.
