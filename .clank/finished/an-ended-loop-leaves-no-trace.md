# an-ended-loop-leaves-no-trace
# An ended loop leaves no trace on screen

## Problem

When a loop ends, the TUI keeps showing `loop ended: <reason>` on the
agent's row until that agent starts another loop — i.e. forever. The user
wants it gone as soon as the loop is over. The record behind it is
`Kept::LoopEnded` (`crates/cli/src/agent_store/state.rs`), written by
`agent_loop::end` and surfaced through `agent_loop::Shown.ended` to
`clank status`, the TUI (`status_tui/render.rs`, `loop_ended` in
`status_tui/mod.rs`), the remote projection and `page.html`, and
`clank loop show`.

## Model

A loop is LOOP.md existing. When it stops existing there is nothing to
show. Nothing persists an ended loop.

## Change

- Delete the ended-loop record and every reader: `Ended`, `Shown.ended`,
  `Kept::LoopEnded` and its writes, the TUI/status/remote/page rendering,
  and the `loop show` "last one ended" branch. `Shown` reduces to the
  running loop's first line (or goes away if an `Option<String>` says it).
- Existing agent state files may hold a `loop_ended` key: loading them
  must keep working (check how unknown kept keys are treated; add a test
  with the old bytes if anything has to change).
- `clank loop end -m <why>` still requires the reason — it is the agent
  stating its end condition was met — and prints it in its confirmation
  (today it prints the instruction's first line where the reason belongs).
- Sweep README, skill text, help, book reference, browser check.js, and
  tests for ended-loop wording.

## Acceptance

- After `clank loop end`, the agent's status/TUI row/remote show no loop
  at all.
- `clank loop end` prints the reason given.
- An agent state file written by the previous build (with `loop_ended`)
  still loads.
