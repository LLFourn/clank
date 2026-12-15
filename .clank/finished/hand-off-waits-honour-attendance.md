# hand-off-waits-honour-attendance

An agy agent that runs `clank attend` while owing already-delivered work loops: its
background `clank wait` returns at once with the work it was already shown, the next Stop
finds no wait registered and asks for another, and so on to agy's continuation cap.

## Report (2026-12-15, the agy master in ~/docs/quantum)

With auto on and its plan at gate CONTINUE (`master … next=Continue`), the master dispatched
teams and declared them (`clank attend defect-ag`, `clank attend defect-codex`, plus two
`--for` commit waits). Each Stop asked for `clank wait`; each wait exited at once with
`next=Continue`. Another agy agent hit the same loop. Both turned auto off to end a turn.

## Diagnosis

Attendance quiets received work only on the Stop path: `turn_policy`'s
`SessionState::recovery_quiet` / `parked`, where Claude's wait lives. A hand-off harness
(agy, Grok) waits in a separate client, which `present_to`
(`crates/cli/src/cli/monitor/clients/serving.rs`) serves from `owed_for` without consulting
the session's attendance, so a received item (a repeating `master: continue`) is presented
on admission and the wait retires.

## Deliverable

One rule decides what an attending agent is woken with, whichever carrier it waits in: an
agent wait presents only work the session has not received while an attendance quiets it,
as a parked Stop does (`a_session_start_presents_only_unreceived_work_while_attending`). New
work still wakes it, and the attendance's `--expect` check-in still reaches it through the
wait. Prefer the wait asking the same turn-policy decision over a second copy of the
filter in serving. Regression: an agy session attending with a received `master: continue`
owed keeps its wait parked across Stops (no ArmWait loop), and an unreceived item still
returns it.
