# agy-can-be-nudged

## Problem

**An unreachable or broken `agy` agent cannot be nudged.** `resume::candidate(Tool::Agy)` returns `None` (`not nudged: this harness has no way to resume that cancels nothing`), `composer::composer(Tool::Agy, _)` returns `Composer::Unreadable`, `prompt_record::input(Tool::Agy, _)` returns `None`, and `pane_input::readable(Tool::Agy)` is `false`. Although `agy` was observed queuing a typed line + Enter behind a running turn without cancelling it, `clank` has no `agy` TUI composer reader to verify the input is empty and not in `!` bash mode, and no prompt-confirmation parser for `transcript_full.jsonl`.

Split from `agy-keeps-its-wait`, which fixes the stranded wait that made the `~/docs/quantum` agent unreachable in the first place. This plan makes an unreachable `agy` recoverable at all.

## Probe first, in a scratch workspace

Before changing composer, prompt-confirmation, or resume code, run live probes on installed `agy` (recording exact `agy --version`, date, and conditions in `docs/harness-support.toml` and `resume::EVIDENCE`, and saving scrubbed fixtures under tests; never touching the user's real conversations, config, or credentials, and killing every process started):

1. **Pane screen captures** (using the same ANSI-preserving screen dump `zellij action dump-screen` produces):
   - empty input (idle, with and without placeholder, and while a turn is running);
   - typed single-line and multi-line draft;
   - `!` bash mode (empty bash prompt and with a command typed), confirming what unambiguously distinguishes bash mode from an ordinary prompt and from scrollback history;
   - scrolled, covered, or history-echoed prompts without bounding chrome (must read `Composer::Unreadable`).
2. **Non-cancelling queued submit and transcript receipt**:
   - Start a long turn (e.g., writing a long text response with no tools) and send `write-chars` (with leading space, as `pane_input::deliver` does) + CR (`13`) to `agy`'s pane. Confirm the running turn finishes uncancelled and the queued line runs next (re-verifying the 2026-12-07 observation on current `agy` for `resume::EVIDENCE`).
   - Observe **when** `agy` appends the accepted prompt to `transcript_full.jsonl` both when idle and when queued behind a running turn: whether it writes an enqueue or `USER_INPUT` line within `pane_input::ATTEMPT` (8s) of CR, or only after the running turn finishes. If `agy` writes nothing to `transcript_full.jsonl` until a long running turn ends, handle that explicitly (or raise a `clank block` if safe confirmation cannot be satisfied without changing `deliver`'s contract).

## Design

### `agy` composer reader, prompt receipt confirmation, and typed resume

- **`crates/cli/src/cli/composer.rs`**:
  - Add `Tool::Agy` support to `composer(tool, screen)` based on the captured `agy` screen fixtures: locate `agy`'s bounded input chrome, recognize empty/placeholder as `Composer::Empty`, typed single- or multi-line text as `Composer::Draft`, `!` bash mode as `Composer::Shell`, and anything unbounded, covered, or unrecognized as `Composer::Unreadable` (fail closed).
  - Add unit tests using scrubbed real `agy` screen fixtures covering empty, placeholder, single-line draft, multi-line draft, `!` bash mode, history echo, and truncated/unbounded screens.
- **`crates/cli/src/cli/prompt_record.rs`**:
  - Implement `Tool::Agy` in `prompt_record::input(tool, line)`: extract the user prompt text from `USER_INPUT` lines in `transcript_full.jsonl` (unwrapping `<USER_REQUEST>\n...\n</USER_REQUEST>` consistently with `recovery::agy_request`, and supporting any queued-prompt record observed in the probe), returning `None` for `SYSTEM_MESSAGE`, `PLANNER_RESPONSE`, and tool steps.
  - Add unit tests covering `agy` `USER_INPUT` matching, leading-space tolerance via `is_payload`, and ignoring `SYSTEM_MESSAGE` / `PLANNER_RESPONSE`.
- **`crates/cli/src/cli/pane_input.rs`**:
  - Include `Tool::Agy` in `readable(tool)` so `submit_async`, `deliver`, `interrupt_and_submit`, and `admit_write` read `agy`'s composer, confirm via `prompt_record`, and refuse typing when in bash mode, holding a draft, or unreadable.
  - Keep `enter_argv` (CR `13`) for `agy` submit (or whatever key the probe confirms queues cleanly without cancelling).
  - Update `pane_input.rs` unit tests to cover `Tool::Agy` empty/draft/shell/unreadable/confirmed delivery paths.
- **`crates/cli/src/cli/resume.rs`**:
  - Return `Some(Resume::TypedSubmit)` for `Tool::Agy` in `candidate(tool)` and add `Tool::Agy`'s live observation to `EVIDENCE` (version, date, observed queue behaviour, and draft-race caveat).
  - Update `resume::tests::the_tool_decides_the_candidate` and any recovery/status tests that pinned `Tool::Agy` as non-resumable (`reach_tests.rs`, `recovery_tests.rs`, `setup.rs` tests if affected).
- **`docs/harness-support.toml`**:
  - Record the new `agy` screen/bash-mode/queued-submit/transcript-receipt probes with version and conditions, and remove the outdated note that `clank` cannot read `agy`'s input line or nudge it.

## Invariants touched

- **I8** (wire protocol): no monitor wire messages change.
- **I10** (no new polling): no new timers or polls introduced.
- **I13** (every invariant names its enforcement): no pinned invariant test is weakened or deleted.

## Acceptance

- `composer::composer(Tool::Agy, screen)` accurately classifies captured `agy` screens as `Empty`, `Draft`, `Shell` (`!` bash mode), or `Unreadable` (failing closed on missing chrome or history echoes).
- `prompt_record::input(Tool::Agy, line)` confirms typed prompts from `agy`'s `transcript_full.jsonl` and ignores system/model/tool steps.
- `resume::candidate(Tool::Agy)` returns `Some(Resume::TypedSubmit)` with recorded `EVIDENCE`, and recovery dispatches typed nudges to an unreachable `agy` agent whose composer reads `Empty` while refusing when it reads `Draft`, `Shell`, or `Unreadable`.
- `docs/harness-support.toml` records all live probes with `agy`'s version, date, and conditions.
- `cargo test` (including `harness_support`, `hook_is_a_messenger`, `hook_reach`, `harness_adapter_boundary`, `invariants_registry`, `timed_wait_boundary`, `wire_golden`) passes cleanly.

## Out of scope

- User-command `!` execution in `agy` panes (`user_command/dispatch.rs` remains Claude-only).
- `agy agentapi` / ACP / sidecar recovery transports.
