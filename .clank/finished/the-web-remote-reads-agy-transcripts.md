# the-web-remote-reads-agy-transcripts
# The web remote reads agy transcripts

## Problem

The web remote shows nothing of an agy agent's conversation.
`crates/cli/src/cli/web/transcript.rs` `has_adapter` admits only Claude,
Codex and Grok, and `parse_at` yields nothing for agy — although
`transcript_path` already resolves agy's file (`agy_derived`:
`~/.gemini/antigravity-cli/brain/<conversation>/.system_generated/logs/transcript_full.jsonl`,
or the hook-recorded `transcriptPath`). An agy master (e.g. quantum's) is
therefore invisible through `clank remote`.

## Change

Add an `agy` parser module beside `claude`/`codex`/`grok` in
`web/transcript.rs`, admit `Tool::Agy` in `has_adapter`, and route it in
`parse_at`. Map agy's steps (one JSON object per line: `type`, `status`,
`step_index`, `created_at`, `source`, `content`, and on PLANNER_RESPONSE
`model`, `thinking`, `tool_calls`) onto the existing `Parsed` turns/outputs:

- `USER_INPUT` → a user turn; the text is the `<USER_REQUEST>` body
  (agy wraps the typed line), not the wrapper.
- `PLANNER_RESPONSE` → assistant text from `content`; its `tool_calls` →
  tool-call entries; `thinking` is not shown unless the other adapters
  show thinking (match them).
- `SYSTEM_MESSAGE` → shown the way the other adapters show harness/system
  injections (Stop-hook continuations `Stop hook blocked termination: …`
  and background-task notices included); if they hide such lines, hide them.
- `GENERIC` tool/command steps → tool outputs paired with their call where
  the record makes the pairing evident; `CANCELED` status shown as
  interrupted, as the others show an interrupted turn.

Identity: use `step_index` as the stable id (agy assigns no message ids).
Find out from the fixtures whether agy rewrites or appends a step whose
status changes (RUNNING → DONE); the parser must not show one step twice
or drop its final state — key by `step_index` so a later line for the same
step supersedes the earlier.

Questions (agy's ask-the-user tool) are out of scope: no recorded payload
exists. A question step renders as an ordinary tool call.

## Evidence and tests

Build tests from the recorded fixtures already in the tree
(`crates/core/tests/fixtures/agy/transcript_*.jsonl`, observed on agy
1.5.29/1.5.30): a user line's text without its wrapper, an assistant reply,
a tool call and its output, a Stop-hook SYSTEM_MESSAGE, a CANCELED step,
and the RUNNING→DONE supersession. Add the claim to
`docs/harness-support.toml` with its provenance (observed, those fixtures).
In-process tests only (`cargo test -p clank --lib cli::web::transcript`).

Out of scope: OpenCode (no transcript file to read); agy questions.
