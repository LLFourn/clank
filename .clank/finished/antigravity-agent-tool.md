# antigravity-agent-tool
# antigravity-agent-tool: clank drives Google's Antigravity CLI (`agy`) as an agent tool

LLFourn asked (7 Dec): "Please add antigravity (agy) support to clank". `agy` should be a tool you
can name in `clank agent add <name> --tool agy`, launched by `clank agent start`, bound to its
session, woken for work, and covered by `clank setup`, like claude, codex, grok and opencode.

## What agy offers (agy 1.5.25 at ~/.local/bin/agy, read from `agy --help` and its embedded docs)

- **Launch/resume:** interactive by default; `--conversation <id>` (alias `-r`/`--resume`) resumes
  a conversation by id, `--continue` the latest. `--agent`, `--model`, `--mode`, `--settings`
  (per-session settings JSON), `--dangerously-skip-permissions`, `--add-dir`.
- **Lifecycle hooks** in a `hooks.json` (documented as "your customization root directory, e.g.
  `.agents/hooks.json`"; plugins ship `plugins/<name>/hooks.json`). Hooks are `sh -c` commands,
  JSON on stdin and stdout, default timeout 30s (`timeout` field, seconds). Failures fail OPEN.
  Events: `SessionStart`, `PreToolUse`, `PostToolUse`, `PreInvocation`, `PostInvocation`, `Stop`.
  No SessionEnd.
  - Every payload carries `conversationId`, `workspacePaths`, `transcriptPath`, `cwd`,
    `hookEventName`, `lastUserInput`.
  - `Stop` gets `terminationReason` (`NO_TOOL_CALL` = normal turn end, `USER_CANCELED`, `ERROR`,
    …), `fullyIdle` (all background tasks done) and `continuationActive`; it answers
    `{"decision":"continue","reason":"…"}` to block the stop and re-enter the loop with `reason`
    injected as a system message. This is the same shape clank's Grok adapter already answers.
  - `PreInvocation` can inject a `systemMessage`/`userMessage` before the model runs.
- **Plugins** (`agy plugin install`) bundle hooks, MCP servers and skills.
- **Env:** the binary names `ANTIGRAVITY_CONVERSATION_ID`; whether `agy` exports it into the
  shells its `run_command` tool spawns is unverified.

## Research first (by experiment in a scratch directory, never in a live agent's pane)

Record each answer, with agy's version, in the code next to what relies on it, the way
`resume.rs`'s `EVIDENCE` records Claude's and Codex's:

1. Where a USER-level `hooks.json` lives (so `clank setup` can install it once, like the other
   tools' global hooks), or whether it must be a plugin or a per-repo `.agents/hooks.json`. Prefer
   whatever agy documents for a user-wide hook; don't write into a repo's tree.
2. Whether `ANTIGRAVITY_CONVERSATION_ID` (or another variable) is set in `run_command` shells, so
   `clank` run by the agent resolves its session the way Claude's and opencode's do. If not, how
   identity resolves (Grok resolves via the newest session dir for the cwd).
3. Whether the `Stop` hook's 30s default can be raised per handler to cover clank's handoff
   budget, and what agy does on `continue` while `continuationActive` is already true.
4. Whether typed input into a running agy turn queues or cancels it. That decides
   `resume::candidate(Tool::Agy)`: a typed submit only if it provably cancels nothing, else
   `None` like Grok.
5. How agy loads skills, so `clank setup` installs the clank-master / clank-reviewer /
   clank-standby skills where agy finds them.

## What to build

- `Tool::Agy` in `crates/core/src/vocab.rs`, serialized as `agy` (the binary's name, as
  `opencode` is). Walk every `match` on `Tool` and every `Tool::Grok` site (about 176 across 37
  files) and give agy its own answer; never copy grok's by default where the research says
  otherwise.
- Launch: `clank agent start` composes the `agy` argv, including resume by `--conversation <id>`.
  `clank agent add --tool agy` and `clank agent config` work. Follow the grok_launch / opencode
  module layout: an `agy_launch.rs`, `agy_hook.rs` and `agy_setup.rs` with their tests.
- Hooks: `SessionStart` binds the session to its label; `Stop` reports the turn end to the monitor
  and answers with clank's verdict on agy's wire, the way `grok_hook.rs` does for Grok. A Stop with
  `continuationActive` must not loop.
- Setup: `clank setup` installs the hook and skills where research says, idempotently, and
  validates them like the other tools' setups. It must not overwrite a user's own `hooks.json`
  entries (merge by a named hook, which agy's format supports).
- README and docs list agy wherever the other tools are listed; the skills' tool lists too.

## Tests

- In-process tests for launch argv (fresh and resume), hook routing (SessionStart binds, Stop
  reports and frames `continue`/silence correctly, `continuationActive` doesn't loop), setup's
  merge into an existing `hooks.json` keeping foreign entries, and the resume candidate.
- No test spawns `agy` or the clank binary. Research experiments are run by hand and recorded, not
  committed as tests.
- Run the touched modules' tests, the full `-p clank --lib`, and the source gates that cover the
  files changed (`zellij_ownership_boundary`, `git_boundary` …).

## Out of scope

- agy's remote agents (`--remote-agent`), its ACP server, and Remote Control.
