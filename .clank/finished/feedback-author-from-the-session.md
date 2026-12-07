# feedback-author-from-the-session
# feedback-author-from-the-session: a reviewer's verdict is attributed to its own session

LLFourn (7 Dec): "I would really like you to queue a plan so it's not mandatory to have author.
Should be able to figure it out from the session."

## Now

`clank feedback write` requires `--author <AGENT>` (`crates/cli/src/cli/feedback.rs:28`). Its help
says it is explicit on purpose, so the gate's per-reviewer count is not "guessed from whichever
session happens to run the command". Nothing checks the label, though: any valid label is accepted,
including one off the roster or one that differs from the session's own binding. So the flag costs
every reviewer a typed label on every verdict and protects against nothing.

The session's binding is not a guess: it is what `clank as` / the SessionStart hook recorded, and
`clank events read|ack` already default `--author` to it through `resolve_author`
(`crates/cli/src/cli/events.rs:101`, via `agent_env::resolve_identity_from_env`).

## What to build

- `--author` becomes optional on `clank feedback write`. Omitted, the verdict is attributed to the
  calling session's bound agent, resolved the way `events` resolves it. One resolver serves both;
  don't copy it.
- A session that is not bound and gives no `--author` is refused with a message naming `clank as
  <agent>` and `--author`. Never fall back to a guess.
- `--author` given explicitly from a bound session that names a DIFFERENT agent is refused as a
  mistake, naming both labels. A person, or an unbound shell, can still pass `--author`.
- Rewrite the flag's help to the new contract.
- Every place that teaches or composes the command drops the mandatory `--author`: the reviewer and
  standby skills (`setup_assets/skill_reviewer.md:42` …), README, wake hints and any composed
  command in `agent_env.rs` / `setup.rs`, plus codex's allowed-commands list if it pins the shape.
  Grep the whole repo for `feedback write` and `--author`, not only `crates/*/src`. Keep
  `.clank/finished/` history as it is.

## Tests

- In-process: omitted `--author` from a bound session writes the verdict under that label; unbound
  and omitted is refused; explicit and mismatched with the binding is refused; explicit from an
  unbound caller is accepted.
- The CLI/README usage tests in `cli::command` keep passing with the new shape.
- No test spawns the clank binary. Run `cargo test -p clank --lib` for the touched modules, then the
  whole lib suite, and the `it` gates covering changed files, with the agent session env vars unset.

## Out of scope

- Who may write a verdict. Same-user processes get no boundary; this only stops a mistyped or
  stale label.
