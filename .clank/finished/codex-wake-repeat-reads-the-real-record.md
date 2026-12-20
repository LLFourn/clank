# codex-wake-repeat-reads-the-real-record
# wake_repeat's Codex boundary reads the messages Codex actually records

`wake_repeat::codex_boundary` (crates/cli/src/cli/wake_repeat.rs ~166)
matches `event_msg` entries of type `user_message` and `agent_message`.
codex-0-179-input-is-readable established that none of the 423 Codex
rollouts on this machine (cli 0.149.0–0.179.0) contains either. Codex
records a person's or a typed prompt as `event_msg`/`item_completed`
with `item.type == "UserMessage"`, and presumably the model's reply as a
matching agent item; verify that shape from real rollouts. So today
only task events move the boundary.

Find out what the boundary is for: what a repeated wake is, and which
messages should reset it. Read it from the captured rollout lines in
crates/cli/tests/fixtures/codex_screens/0.179.0/rollout-prompts.jsonl
and from real rollouts read without changing them. Then make it match
the recorded shape for every cli version present, keeping one fixture
per shape.

Sweep the belief, not just this match: grep for any other reader of
Codex rollouts that assumes `user_message` or `agent_message`, and list
what each hit does.

Acceptance:
- Tests from captured rollout lines show that a UserMessage or an
  agent reply moves the boundary, and that an unrelated item does not.
- A mutation that puts back the old match fails the tests.
- Targeted: `cargo test -p clank --lib cli::wake_repeat`, plus the
  module of every file touched.

## Inventory

`grep -rn "user_message\|agent_message"` over the repo (target/ and .git/
excluded), each hit and what it reads:

- `crates/cli/src/cli/wake_repeat.rs` (`codex_boundary`'s `MESSAGES` and
  its test's `agent_message` lines): Codex rollout records. The reader
  this plan fixes; it now places by `item_completed` `UserMessage` and
  `AgentMessage` items named by `turn_id`.
- `crates/cli/src/cli/monitor/reach_tests.rs:23` (`CODEX_SAID`): a
  synthetic Codex rollout line in the shape Codex never writes, standing
  for "more of the same turn" in
  `a_turn_begun_between_the_look_and_the_send_is_never_typed_into` and the
  unplaced-Stop tests. It feeds `codex_boundary` through
  `recovery::stop_reported`, so it is fixed here to the real
  `item_completed`/`AgentMessage` shape; with the old shape that test
  fails once the boundary reads the real record.
- `crates/cli/src/cli/prompt_record.rs:9`: a doc comment saying no rollout
  holds a `user_message` event; the reader already matches `UserMessage`
  items (codex-0-179-input-is-readable). No fix.
- `crates/cli/tests/fixtures/codex_screens/0.179.0/CONDITIONS:89` ("No
  `user_message` event was written") and the `last_agent_message` field of
  `task_complete` lines in `rollout-prompts.jsonl` and in
  `crates/cli/src/cli/recovery.rs:5086`'s test line: observations and a
  field of a turn event, not readers. Recovery's Codex reader
  (`recovery::codex`) reads only `task_started`, `task_complete` and
  `turn_aborted`. No fix.
- `crates/core/src/harness/agy.rs:327`, `crates/cli/src/cli/agy_hook_tests.rs:20`,
  `crates/core/tests/fixtures/agy/manifest.json:55`
  (`stop_after_cap_user_message.json`): an agy hook fixture's file name,
  not a Codex protocol. No fix.
- `crates/cli/src/cli/web/transcript.rs:1762`
  (`a_person_quoting_an_agent_message_...`): Claude transcript test about
  `<agent-message>` peer tags. No fix.
- `.clank/finished/codex-0-179-input-is-readable.md`, this plan: narrative.

No app-server JSON-RPC reader in the repo names `user_message`,
`agent_message`, `userMessage` or `agentMessage`; the Codex test servers
(`crates/cli/tests/support/codex_*.rs`, `tests/it/codex_question_protocol.rs`)
speak the Responses API's `message` items. Nothing needs a separately
scoped follow-up.
