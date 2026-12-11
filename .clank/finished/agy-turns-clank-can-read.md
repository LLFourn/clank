# agy turns clank can read

## Problem

Two ways an agy agent goes deaf, and clank says neither:

1. **A person's Esc while the Stop hook is parked.** agy kills the hook
   (no signal trap runs, docs/harness-support.toml agy entry), the monitor
   sees the park lost, and the agent sits at its prompt. `clank status`
   says `unknown`: `recovery::RecordReader::read` has `Tool::Agy => None`,
   so the activity is always `Unobserved`, and `NoWaiter` + `Unobserved`
   renders `UNKNOWN` (`agent_state::doing`). Seen live 2026-12-11 in
   ~/docs/quantum: `ag` (conversation c126829f) was cancelled at 20:10:14
   after its turn ended at 20:01; work was owed and nothing said so.
2. **agy's ten-continuation cap.** The Stop after the tenth continuation
   is classified `Kind::Capped` and routed `Ignore` (`agy_hook::route`):
   correct, since agy drops a continue from it, but the agent is then
   unparked with nothing recording why, and owed work waits for a person
   who is never told.

The shared cause is that clank reads no agy record, so it knows nothing
of an agy turn. Separately, clank reads no agy composer, so it cannot
type to an agy pane safely: `resume::candidate(Tool::Agy)` is `None`.
These are two capabilities, not one — a readable record does not make
typing safe — and this plan treats them separately.

## Design

### Probe

All probing is in a **scratch workspace with a scratch agy conversation**,
never the user's real conversations, and nothing captured may carry
credentials, login URLs or tokens. Record agy's version with each result
in the agy entry of `docs/harness-support.toml`, and commit scrubbed
fixtures under `crates/core/tests/fixtures/agy/`.

- **The record.** agy already sends `transcriptPath`
  (`brain/<id>/.system_generated/logs/transcript_full.jsonl`) in its
  SessionStart and Stop payloads (`fixtures/agy/session_start.json`).
  Probe that append-only JSONL first: what it writes when a turn starts
  (a user message), when the model ends a turn, when a turn fails, and
  when Esc cancels it. Only if it lacks a fact clank needs, look at
  `conversations/<id>.db` or agy's text log (`Cancelling conversation
  <id>`).
- **Two Esc cases, separately.** (a) Esc during an active model turn.
  (b) The reported sequence: the model turn has already ended, its Stop
  is parked in clank's hook, then Esc kills the hook. Do not assume (b)
  writes an interrupted turn; record what it writes, if anything.
- **The composer**, for the conditional recovery below: agy's TUI screen
  with empty input, with a draft, in any shell or other mode, and while
  a turn runs or a Stop is parked; the submit key; and whether typing
  and submitting interrupts a running turn or a parked hook.

### Read agy's record

Wire agy's transcript the way the other harnesses' are wired:
`harness::agy::ADAPTER.start_sends_transcript` becomes true, and
SessionStart/Stop stop dropping `transcriptPath`. That reaches
`recovery::record_source`, `web::transcript::transcript_path`,
`prompt_record::Tail` and Stop turn placement. Give `RecordReader` an agy
arm that yields the same `Fact`s the other harnesses do (`Started`,
`Ended { outcome: Completed | Interrupted | Failed }`), from what the
probe shows is authoritative. Nothing downstream special-cases agy.

What this gives each Esc case:

- (a) An Esc-cancelled turn reads `Activity::Interrupted`, and the
  existing `HandsOff::Interrupted` path says INTERRUPTED.
- (b) The agent reads whatever the record proves. If agy writes nothing
  for a parked-Stop Esc, that is `Idle` (its last turn completed). That
  is still accurate and not `unknown`, and with no waiter it becomes
  `unreachable <age>` through the existing path. A missing waiter, or
  a cancellation logged earlier, is never promoted to a current
  `Interrupted` fact. Any auxiliary log evidence must be tied to the
  bound conversation and to the current park/turn, or it is not used.
  If no authoritative signal exists, say so in the doc.

If the probe forces a SQLite source rather than the JSONL transcript,
keep the monitor's invariants: observation is event-driven (including
WAL changes), access is read-only, bounded and nonblocking, and no
binary database is fed through the JSONL `Tail`.

### The cap: recover it, or say it

A typed line resets agy's `executionNum` (observed 2026-12-10). Recovering
a capped agent by typing therefore needs BOTH of these:

1. **An agy composer reader** in `composer.rs`, consulted by
   `pane_input::readable`/`admit_write`, backed by captured native
   screen fixtures. It must tell empty input from a draft, from a shell
   or other mode, and from an unknown screen, and it keeps the existing
   fail-closed delivery behaviour.
2. **Receipt support.** `prompt_record::input` must confirm the exact
   submitted text for the bound conversation after the attempt's baseline,
   not merely any `Started` fact.

If the probe establishes both, enable `Resume::TypedSubmit` for agy with
a `resume::Evidence` entry. A capped agent owed work is then nudged by the
ordinary path, as Claude and Codex are, and `stall_nudge` follows because
it is derived from `resume::candidate`.

If either cannot be established, keep `resume::candidate(Tool::Agy)` as
`None`. Instead, the capped Stop is recorded while the hook is still alive
to see it, and the agent reads `waiting for you · agy's continuation cap`
through the existing `HandsOff::WaitingForYou`. docs/harness-support.toml
says which capability was missing.

## Acceptance

- An agy turn cancelled by Esc mid-turn shows INTERRUPTED in
  `clank status`. A test drives the agy reader over the captured fixture
  and asserts the `Activity`.
- After a parked-Stop Esc, the agent shows the state the probe proved
  (`Interrupted` or `Idle`, or `unreachable` with no waiter), never
  `unknown`. A test covers it from the captured fixture, and a test shows
  that an old cancellation is not read as current.
- An agy agent past the cap with work owed takes one of the two paths
  above:
  - Typed resume: wiring tests go through the real delivery
    admission/receipt path, including refusal on a draft/shell/unknown
    screen, and an unrelated or old message not counting as receipt.
  - Fallback: a test through `agy_hook::route`'s call site shows the
    capped Stop recorded and the `waiting for you` clause.
- `resume::candidate(Tool::Agy)` and its test match the path taken.
- README's agy section and docs/harness-support.toml describe the new
  behaviour. The sentence "clank nudges no agy turn" is updated, or kept
  with its reason.

## Out of scope

- Other harnesses' readers.
- Any change to how the cap itself is classified (`Kind::Capped` stays).
