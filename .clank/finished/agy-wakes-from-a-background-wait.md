# agy-wakes-from-a-background-wait
# agy wakes from a background wait

## Problem

clank drives agy by parking its Stop hook until there is work, then
answering `continue`. Two failures follow from that design, both seen live
in ~/docs/quantum:

1. agy caps Stop-hook continuations at ten per execution. Every review
   round spends one, so an agy master stalls after about ten rounds
   (`waiting for you · agy's continuation cap`, 2026-12-12: nine hook
   continuations after the person's last message, then the capped Stop).
2. A person's Esc kills a parked hook, and nothing re-arms it.

Claude avoids both because its Stop runs under `asyncRewake`: the turn
ends and the hook waits beside the idle session. agy has no async hook
("Hooks run synchronously and block the agent loop (no async execution)",
agy 1.5.30's embedded hook docs), and the cap cannot be configured.

## What agy allows (probed 2026-12-13, agy 1.5.30, scratch workspaces)

- A background `run_command` (the model's own tool, with `WaitMsBeforeAsync`)
  that exits while the model is idle wakes it within about a second, with
  a SYSTEM_MESSAGE carrying the command's stdout.
- That wake starts a fresh execution with `executionNum` 0. Fifteen wake
  cycles in a row read 0 on every Stop. Alternating hook continue/`{}` with
  background wakes read 0,1,0,1: a background wake resets the Stop
  continuation counter.
- An exit while a turn runs is folded into that turn.
- Hooks cannot start an agy background task: an injected `toolCall` step
  failed the turn. An injected `userMessage` does not reset the counter.

Recorded hook logs: scratchpad agy-lab2 `rec*/log`. Copy what the
implementation needs into fixtures; that scratch path will not survive.

## Design

agy joins the handoff model Grok already uses (`Stop::Handoff`,
`Deadline::NeverParks`, `Report::Handoff`, `turn_policy::handoff_verdict`,
the automatic waiter in `wait.rs` and `monitor/clients.rs`). This is not
a second loop. Where those pieces are Grok-specific today, they are
generalized by adapter behaviour:

- `automatic_grok_client` in `monitor/clients.rs` and `automatic_grok`/
  `run_automatic_grok` in `wait.rs`. These match `Stop::Handoff` and then
  call `grok_setup::launch_home`, which would misroute agy.
- Whatever else names Grok while meaning "a harness that hands off".

Decisions stay in the monitor. The hook only transports and frames
payloads.

1. **agy's adapter moves to `Stop::Handoff` / `Deadline::NeverParks`.**
   The Stop hook answers at once. `handoff_verdict` asks the agent to arm
   a background `clank wait` (`Notice::ArmWait`) only when no wait is
   registered and none was asked for this turn (`continued`), so a failing
   wait cannot loop into the cap. That answers the "refuses ten times"
   question: it asks once, as Grok does, and keeps the slow-monitor re-arm
   and stale-session silence Grok has. Test the registration gap, and a
   wait exiting around Stop admission.
2. **The capped Stop under handoff.** `Report::Handoff`/`native_turn_end`
   today carry neither `place` nor `capped` and do not `record_stop`.
   Extend them so a capped agy Stop still records and reads `waiting for
   you · agy's continuation cap` (bump `PROTO` with an append-only `PINS`
   entry, invariant I8). Under the new loop it is only reachable if every
   wake fails.
3. **The waiter is agy's native background `run_command`** with
   `WaitMsBeforeAsync`, whose exit wakes the model (fresh execution,
   `executionNum` 0). It reuses the checked stdout delivery boundary and
   current-session custody: a presentation is recorded only after
   successful output, inbox events stay owed until acknowledged,
   duplicate or superseded waiters are rejected, and a cancelled or failed
   wait is not a presentation. "Once" means one receipt per accepted
   emission. The wake prompt stays within the output limit the probe
   measures. The waiter is the delivery carrier, not attended work, so it
   is not wrapped in `clank run`/`attend`.
4. **Sandbox.** A model's `run_command` runs inside agy's terminal
   sandbox, which blocks `/tmp/clank-socks/` (README's agy sandbox
   section). The standing instruction must name the invocation that
   works: `BypassSandbox`, a permission approval, or whatever the probe
   finds. A wait that fails with EPERM must surface as a failed wait
   (no presentation, the existing failure path), not as a silent re-arm
   loop.
5. **Arming on start and resume.** agy's SessionStart `injectSteps` is
   not recorded as reaching the model (`session_start_reaches_model:
   false`), `emit_session_start` emits only on pending work, and
   `--conversation <id>` resume fires no SessionStart (`agy_launch.rs`).
   The initial prompt therefore carries the arming instruction the way
   Grok's does (`agent.rs` `resolve_initial_prompt`,
   `DEFAULT_AUTO_PROMPT_GROK`), the agy skill text states it, and the first
   Stop's `ArmWait` covers whatever is left.
6. **Run-ended notices (I1).** With nothing parked, agy reports
   background completion natively (`reports_background_completion:
   true`, docs/harness-support.toml). Review I1 so agy's own task-finished
   wake and clank's run-ended notice do not double-wake. I1 currently names
   agy 1.5.25 and pins `turn_policy/tests.rs::an_agy_run_ending_wakes_its_parked_agent`.
   The pinned protection is preserved: the test is updated so it still
   proves a run's end reaches the agent under the new loop, through agy's
   native wake or clank's notice, whichever I1 now names. Weakening or
   deleting it needs the user's explicit sign-off (I13). If the
   implementation finds it cannot keep that protection, it raises a
   `clank block` to ask the user before changing the test.
7. **Activity while a wait is live.** A connected waiter does not prove
   the model is idle. The agy record reader decides activity: a
   background `run_command` step must not open a turn, and a wake's
   SYSTEM_MESSAGE starts one. Status must not read agy's always-running
   task as a turn.
8. **Setup.** With Stop no longer parking, `agy_setup.rs` drops the
   24.9-day `HOOK_TIMEOUT_SECS` ceiling for a short timeout like Grok's
   `RUNNER_TIMEOUT_SECS`, and `clank doctor` follows.

### Probe first, in a scratch workspace

The design depends on these, recorded with agy's version in
docs/harness-support.toml and as scrubbed fixtures:

- **The sandbox:** whether a default `run_command` can reach
  `/tmp/clank-socks/`, what `BypassSandbox: true` does, and whether it
  prompts the person; what EPERM looks like to the waiter.
- **SessionStart:** whether `injectSteps` reaches the model on a fresh
  start.
- **Esc:** whether Esc during an active turn kills the background waiter,
  and whether a Stop follows.
- **Lifetime:** whether a waiter running for hours still wakes the model
  on exit (only 5 minutes were tested); `IsDaemon`; whether leaving out
  `NotificationTimeoutSeconds` keeps agy silent while it runs.
- **Truncation:** whether agy truncates long stdout in the wake message.
- **The record:** how `transcript_full.jsonl` records the background step
  (running, then exit) and the wake's SYSTEM_MESSAGE, idle and mid-turn.

Probing rules: a scratch workspace with a workspace-local
`.agents/hooks.json` and a PATH shim; never the user's real conversations,
config or logs; no credentials, login URLs or tokens captured; kill every
process started.

## Invariants touched

I1 (run-ended notices, and its pinned agy test), I8 (`PROTO`/`PINS` for
the handoff report's new fields), I13 (the I1 pinned test keeps its
protection; weakening or deleting it waits on the user's sign-off).

## Acceptance

- An agy agent receives more than ten consecutive work items with no
  person typing. A test drives that through the Stop hook and the waiter
  wiring: the hook answers without parking, and re-arm is requested only
  when no waiter is live.
- The Stop hook never parks for agy, and a test proves the answer is
  immediate in both cases.
- Work delivered by the waiter's exit is recorded as delivered once,
  whether the exit lands idle or mid-turn.
- `clank status` reads an idle agy agent with a live waiter as waiting
  for work. A live waiter never overrides record evidence of a running
  turn.
- A sandboxed wait that cannot reach the monitor is a failed wait, not a
  presentation, and does not loop. A test covers it through the
  handoff path.
- A resumed agy session (`--conversation`) arms its waiter without a
  person typing.
- The handoff generalization leaves Grok's behaviour unchanged, and
  Grok's existing handoff tests still pass.
- docs/harness-support.toml records the probes with agy's version.
  README's agy section describes the new loop, and the cap paragraph says
  the cap is now only a fallback.

## Out of scope

- Typing into agy's pane (composer reading).
- `agy agentapi send-message`, sidecars, ACP or stream-json modes.
