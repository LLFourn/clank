# attend-a-foreign-repo

An orchestrating master waiting on child team repos needs today: one background
`clank wait --for commit --repo <dir>` per child, its own inbox for their `clank send`
replies, and timers to poll `clank status --repo <dir>` for stalls (reported by the agy
master in ~/docs/quantum, 2026-12-16). A grok child sat `past its deadline · check-in due`
in `waiting for work` (its harness cannot be resumed without cancelling something) until
the parent sent it a manual check-in.

## Deliverable

`clank attend --repo <child> [--until commit|reply|finished] --expect <d>`: an attendance
whose end is an event in another repo, so the parent's own wait wakes when the child
commits, replies, or stalls (the child agent's own check-in/stall state, not only the
parent's timer). One wait covers every child. Reuse the existing foreign-repo wait sources
(`--for`, events watch) rather than adding a parallel mechanism, and decide how a child that
stalls is surfaced to the parent. Depends on `hand-off-waits-honour-attendance` for agy
parents. Separately, look at why the grok child stayed idle at check-in due and whether
clank should nudge it.
