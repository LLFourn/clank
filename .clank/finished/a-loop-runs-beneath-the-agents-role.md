# a-loop-runs-beneath-the-agents-role
# A loop runs beneath the agent's role, not in place of it

## Problem

A reviewer given a loop is never woken to review, yet stays on the team's
reviewer roster, so the gate waits forever for a verdict nobody will be
woken to write. The cause is a half-applied model: `derive_wait_inputs`
(`crates/cli/src/cli/wait.rs`, `Running::Loop` / `Running::Held`) drops
the role's work while `LOOP.md` exists, but nothing else (roster, gate,
promotion) knows about loops.

## Model

A loop is the agent's lowest-priority work, on top of its role — never a
substitute for it. The role's work (reviews, promotions, everything the
role is owed) is delivered exactly as without a loop; the loop is
delivered only when nothing else is owed, which `turn_policy` already
does (`recurring` waits behind every other wake). New role work cuts
through a declared wait (`clank attend` / `clank wait`) like any other
new work does today; only the loop itself is held by a declared wait.

## Change

- Remove the role-suppression from the wait fold: role work is gathered
  regardless of `LOOP.md`; the loop item is added alongside it. Collapse
  `Running` to whatever is still needed for the loop item and for a
  declared wait holding it (or delete it if `recurring` + `waiting_declared`
  already carry that).
- Sweep the class: README, `setup_assets/skill_shared_core.md`, the
  `clank loop` help text, CHANGELOG/book reference, and tests that say a
  loop "replaces" / "stands in for" the role. The TUI should keep the
  agent's tier visible with the loop shown alongside (no longer in place
  of the tier).

## Acceptance

- A reviewer with a loop is woken with a commit review owed, and that
  wake carries the review, not the loop.
- With review work owed and a declared wait running, the review is
  delivered; the loop is not.
- With no role work owed, the loop is delivered at a yield, as now.
- A master with a loop is still handed promotions.
- Tests assert the delivered items per case (mutation: restoring the old
  `Running::Loop` suppression must fail the reviewer test).
