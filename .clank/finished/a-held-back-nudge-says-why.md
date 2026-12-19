# a-held-back-nudge-says-why
# A nudge clank held back says why, not "never answered"

## The complaint

In ~/docs/quantum, the status TUI showed the master `ag` (agy) as
"waiting for you". `clank status` said:

    ag → unreachable 3h · waiting for you · agy is idle with pending work
    and its recovery transport never answered; its pending work is waiting
    for you

The transport was fine. ag's nudges.jsonl shows typed nudges submitted
overnight (last at 02:39). From 06:18 every attempt is logged as
`refused: "no typed was there to try"`. After three, the episode
escalated with `never_there()`'s "its recovery transport never answered".
The user asked "why doesn't it nudge it?", and nothing they could see
told them.

## The mechanism (verified in source)

`typed_send` (crates/cli/src/cli/monitor/custody/transport.rs ~198)
returns `Answer::Unavailable` for four different facts:
1. `upgrade::writing()` refused: this process is stale;
2. `authorized()` false, which is itself several facts from
   `may_send_now`:
   - `last_look` gate not Go: binding, deliverer, auto mode, a question,
     block or attendance, or contended work;
   - the composer was not read as `Composer::Empty`: text in the input
     box, or a screen the composer reader does not recognise;
   - the role could not be resolved;
   - `recovery.may_send` refused;
3. `PaneWrite::NotStarted`: the keys were never sent.

Only `NoPane(why)` keeps its reason. `Outcome::Refused` for `Unavailable`
(recovery.rs ~2265) turns every one into `Transport::absent()`, "no typed
was there to try". `never_there()` (recovery.rs ~627) then escalates as
"never answered".

## Goal

Every refused attempt records the actual reason it was not sent, and the
escalation and status name that reason in words a person can act on.
For example: "ag's input box was not empty", "ag's screen was not a
prompt clank can read", "clank stood down for an update", "a block is
pending", "the keys could not be sent".

- A held-back send (clank chose not to type) must never be described as
  the transport being absent or not answering. Absence wording is kept
  for a real absence: a missing helper, no pane, keys not started.
- Carry the reason as data. Replace the reason-less `Answer::Unavailable`
  at these sites with a typed reason (e.g. `Answer::Held(HeldBack)`, an
  enum, or extend the existing variant), so a new veto cannot be added
  without a reason. `may_send_now` returns why, not `bool`.
- The escalation notice (`never_there` or its successor) names the last
  refusal's reason. When the reasons differed across the attempts, it
  names the most recent and says so.
- The status `state:` line, the TUI and the nudges.jsonl `outcome.reason`
  all show that reason. The durable nudges.jsonl format stays readable:
  old records with the old reason string still parse and display.
- Helper and codex-start transports: same rule wherever they hold back.
  Audit `codex_interrupt.rs`'s `Answer::Unavailable` returns and either
  give them a reason or say in the plan why each is a true absence.

## Out of scope

Whether a held-back send should count toward the escalation limit, and
re-arming recovery automatically once the reason clears. Note in the
finish message whatever the reporting change reveals about that.

## Acceptance

- Unit tests, one per held-back reason, drive `typed_send` or
  `may_send_now` through its seams (a `Typist` fake, a non-empty
  composer screen, a gate hold, a stale writer) and assert the recorded
  outcome reason and the escalation text. Mutation-check that each
  reason's test fails when that reason collapses back into the generic
  one.
- A regression fixture shaped like quantum's: three typed refusals for
  a non-empty composer escalate to a status line that says the input
  box was not empty. It must not contain "never answered".
- An old nudges.jsonl record ("no typed was there to try") still loads
  and displays.
- Targeted tests only: `cargo test -p clank --lib cli::recovery`,
  `cli::monitor`, `cli::agent_state` and `cli::status`, then the whole
  `-p clank --lib` once. No test spawns the clank binary.
