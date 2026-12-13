# agy-keeps-its-wait

## Problem

A failure appeared live in `~/docs/quantum` on build `a0e80fa28b1cfbc6e8131bf0c7659ddb` (`agy` master stuck at `unreachable 25m · not nudged: this harness has no way to resume that cancels nothing`):

**An immediate-delivery `clank wait` strands `agy` with no waiter.** When a Stop hook asks an `agy` agent to arm `clank wait --automatic`, `native_turn_end` sets `wait_asked = Some(now)`. If work is *already* owed when that wait connects, the monitor's `Wake::Arrived` path runs `clients.admit(...)` → `admit_into(...)`, which calls `present_to(...)` on the newcomer before it ever joins `clients.list`. Because `present_to(...)` sends `Note::Items` and immediately retires the connection (`woke == true`), `arriving` empties before `clients.append(&mut arriving)`. `tend(...)` — which runs at the top of the loop and is the **only** caller of `custody.watch(...)` → `SessionState::watched()` — never sees the wait.

   `wait_asked` therefore remains stuck set (`1797154713655` in `~/docs/quantum` even after delivery at `1797154738` and a later Stop at `1797155364`). On the next Stop after the agent finishes that work (with no wait running):
   - if `continued` is `true`, `native_turn_end` keeps `continued = true` (`self.wait_asked.is_some()`) and answers `Silent(WaitArmed)` (leaving `wait_asked` set);
   - if `continued` is `false`, `native_turn_end` computes `unanswered = true` (`self.wait_asked.take().is_some()`) and answers `Silent(WaitNeverRegistered)`.

   Either branch suppresses `Notice::ArmWait` and strands the agent with no waiter. The existing regression test (`agy_tests.rs::a_wait_that_delivers_before_the_asking_turn_ends_is_asked_for_again`) missed this because its helper `a_wait_delivers` manually calls `tend(...)` *before* `serve(...)`, bypassing `admit_into(...)`.

The sibling queued plan `agy-can-be-nudged` covers the fallback (nudging an unreachable `agy`); this plan fixes the cause, so it lands without waiting on that plan's live composer probes.

## Probe first, in a scratch workspace

Record the exact `agy --version`, date and conditions in `docs/harness-support.toml`; never touch the user's real conversations, config or credentials, and kill every process started.

1. **Background wake inside a Stop-hook continuation**:
   - In `~/docs/quantum`, a background task woke a turn that had started under `executionNum = 1` (steps 3388 → 3397 → 3398 → 3439), and the subsequent Stop left `wait_asked` unconsumed (implying `continued == true`). Probe in a scratch workspace whether a background command exit waking from an `executionNum = 1` turn resets or preserves `executionNum`, and record the finding in `docs/harness-support.toml`. (This plan's fix clears `wait_asked` on admission so `turn_policy.rs`'s `continued && (!tracks_asks || self.wait_asked.is_some())` re-arms in both cases.)

## Design

### Register an admitted agent wait before immediate delivery

- In `crates/cli/src/cli/monitor/clients.rs`, pass `custody: &mut Custody` into `admit_into` (or register the newcomer right before `present_to` inside `Clients::admit` / `admit_into`) so that an accepted, non-reporting agent wait (`Served::Agent { author }` with `report.is_none()`, after `client_refusal` and duplicate checks pass) calls `custody.watch(author, client.conn, ...)` **before** `present_to(...)` can deliver immediate work and retire the connection.
- Refused waits (stale session binding, duplicate automatic wait) still return early before `custody.watch(...)`, so a rejected or stale wait never clears `wait_asked` or `unwatched`.
- An immediately-answered wait retires from `present_to` without calling `custody.lost`, clears `wait_asked` and `unwatched` via `watched()`, and leaves `clients.waiters(...)` accurately showing no live connection once retired.
- Update `crates/cli/src/cli/monitor/agy_tests.rs`:
  - Route `a_wait_delivers` / immediate-delivery tests through the real `admit_into` path with a `RepoState` that already has owed work (do not call `tend()` ahead of `serve()`).
  - Assert that after an immediate-delivery wait exits, `wait_asked` is cleared and the next Stop asks `Notice::ArmWait` whether `executionNum` is `0` (`continued = false`) or `1` (`continued = true`).
  - Assert that a refused wait (stale session binding) still does **not** clear `wait_asked`.

## Invariants touched

- **I1** (run-ended notices): untouched; existing pinned tests stay intact.
- **I6** (one stored copy of each fact): `custody.watch` persists `wait_asked` clearing through the existing `TurnCustody::persist` path; no new stored copy.
- **I8** (wire protocol): no monitor wire messages change.
- **I9** (serve loop never blocks on agent locks): `custody.watch` inside `admit_into` uses the same non-blocking `Gathered::of` + try-lock `persist` path `tend()` already uses.
- **I10** (no new polling): no new timers or polls introduced.
- **I13** (every invariant names its enforcement): no pinned invariant test is weakened or deleted.

## Acceptance

- An `agy` agent asked by Stop to arm `clank wait --automatic` whose wait receives already-owed work immediately on `admit_into` clears `wait_asked`; when that revision turn finishes with no wait running, the next Stop asks `ArmWait` again (tested through `admit_into` for both `continued = true` and `continued = false`).
- A refused/stale wait in `admit_into` does not clear `wait_asked`.
- `docs/harness-support.toml` records the `executionNum` probe with `agy`'s version, date, and conditions.
- `cargo test` (including `harness_support`, `hook_is_a_messenger`, `hook_reach`, `harness_adapter_boundary`, `invariants_registry`, `timed_wait_boundary`, `wire_golden`) passes cleanly.
