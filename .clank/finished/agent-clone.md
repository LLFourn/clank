# agent-clone

`clank agent clone <from> <name> [--review <tier>] [--fresh]` adds a new
agent to this repo's roster as a copy of an existing one: the same tool and
launch profile, a new role, and the source's session forked so the clone
starts with its conversation. The TUI agent page gets the same action, where
the new agent's name is typed in.

## Why

The user wants to clone one agent, for example the master into a standby
that shares its context. Neither existing feature does it:

- `clank agent add <name> --tool … --review standby` makes a roster entry,
  but the launch profile has to be retyped and the session starts empty.
- `clank fork create` forks live sessions, but only the whole team, and
  only into a new worktree or clone.

Both halves already exist. `fork.rs` writes a per-agent one-shot `ForkSpec`
(`save_fork_spec`) that `clank agent start` consumes when the agent has no
bound session, and `classify_binding` decides per tool whether a session can
be forked (agy cannot, a dead transcript cannot, `--fresh` opts out).
`agent.rs` inserts roster entries (`add_repo_roster_agent` with an
`AgentDescription`). Clone composes these in one repo; it adds no new
fork mechanism.

## Behaviour

- **Roster entry:** `<name>` gets `<from>`'s `AgentDescription` (tool,
  launch, initial_prompt) unchanged, and the role from `--review`. Without
  `--review` the clone is `standby`: a clone of the master cannot be a
  second master, and a clone of a reviewer should not silently join the
  gate. `--review` takes the same tiers as `agent add` (commit, plan, final,
  gate, standby); there is no way to clone into master (use
  `agent make-master` afterwards).
- **Per-agent settings:** copy the source's per-agent config the way
  `fork create` carbon-copies it (`auto_mode` override and the other
  settings fork copies), never its session binding.
- **Session:** read `<from>`'s binding, classify it with `classify_binding`
  (honouring `--fresh`), and write a `ForkSpec` for `<name>` in this repo:
  Grok gets its `GrokForkIntent` for this repo, OpenCode its usual fork
  preparation path. Print the seed outcome the way `fork create` does
  (forked, or fresh and why) on stderr.
- **Orientation prompt:** the forked session carries the source's whole
  conversation, including who it was. The prompt must override that: "You
  are now `<name>`, a <role> agent in <repo>, cloned from `<from>`'s
  session. You are not `<from>`" and, when the source was the master,
  explicitly that it is not the master and must not run master commands.
  Include the bind instruction `fork create` uses where the tool needs it.
- **Start:** clone never starts anything itself. Publishing the roster
  entry is the launch trigger (`agent.rs::add_with_home` leaves
  roster-to-pane convergence to the status TUI's reconciler), so the new
  agent launches exactly as an added one does, and only once it is visible.
- **Refusals:** `<from>` not on the roster, `<name>` already on the roster or
  not a valid label, a master tier: each fails before anything is written.

## Publication order (invariant)

**The clone is never visible on the roster before its complete launch seed
exists.** Because publishing is what launches it, the reconciler could start
a label whose `ForkSpec` is not yet written and bind a fresh session with no
context and no orientation; writing the spec afterwards cannot repair a
bound launch, and removing the entry cannot undo a started agent. So the
order is fixed, not insert-then-rollback:

1. Inside `insert_roster_agent`'s roster transaction (`edit_roster`, i.e.
   `repo_config::transact` under `config.lock`, which every roster writer,
   `remove_repo_agent_with_policy` included, goes through): check `<from>`
   is rostered and `<name>` is not.
2. Refuse a destination that still holds launch state: a session binding,
   a pending fork spec, or a per-agent `config.json` at
   `.clank/agents/<name>/` left by a removed agent of that name. The error
   names what is there and asks for another name. Nothing is cleared:
   removing an agent keeps its directory on purpose, and its feedback,
   events and other history stay as historical evidence. History alone
   (feedback, events) does not block the name and is never touched.
3. Prepare, still inside the transaction and before publication: copy
   `<from>`'s per-agent settings into a new `config.json` and write the
   `ForkSpec`. Because step 2 refused any existing launch state, these are
   new files.
4. Publish: the `setup` closure returns and the transaction inserts the
   roster entry last. No second path.
5. If preparation or publication fails, remove exactly the files step 3
   created (they did not exist before), before the transaction ends, so no
   other writer can see or claim a half-prepared destination. The roster is
   untouched and any history in the directory is left as it was.

A second clone or add of the same name serialises on the same transaction,
finds the name rostered, and is refused without touching the first's state.

## TUI

On an agent's detail page (`status_tui/input.rs` `DetailAction`), add a
`Clone` action, offered for every role (master included, since cloning the
master is the main case). Its key must not collide with the page's existing
keys (`t c p f m s i u r x`, and `a` is back); `l` is free. The binding and
`detail_action_key` stay one fact as the existing comment requires.

Activating it opens a one-line text input page for the new agent's name,
prefilled empty, validated as an `AgentLabel` and against the roster as it
is typed (show why Enter is refused rather than failing after). Enter moves
to the same review-coverage step the add flow uses (`Mode::AddReviews`),
generalised so it can carry either a library candidate or a clone source;
standby is the default selection. Confirm runs the same core the CLI runs:
the TUI is a front end, never a reimplemented write. Esc backs out at each
step without writing.

## Tests

In-process only (no binary spawning):

- Core: cloning a claude master writes a standby roster entry with the
  source's launch, copies its auto-mode override, and writes a `ForkSpec`
  whose `from_session` is the master's bound session and whose prompt names
  the new label and says it is not the master. `--fresh` writes
  `from_session: None`. An agy source gets a fresh spec (unforkable). A
  Grok source gets a `GrokForkIntent` for this repo.
- Refusals: unknown source, duplicate name, invalid label, master tier:
  nothing written (roster unchanged, no spec file).
- Publication order: a seam on the publish step (the step passed in, so the
  test wraps it) observes that, at the moment the entry is inserted, the
  fork spec and copied config for `<name>` are already on disk. A failing
  preparation step leaves no roster entry and none of the files it created. A clone or add of a name another clone already
  published is refused and leaves that clone's spec and config byte-for-byte
  unchanged. A removed name whose directory still holds a binding, fork spec
  or config is refused, with every byte under `.clank/agents/<name>/` left
  as it was. A removed name holding only retained feedback is accepted: the
  clone succeeds and the feedback files are unchanged; and when its
  preparation fails, the feedback is still unchanged and only the files the
  clone created are gone.
- CLI: `clank agent clone` parses with and without `--review`/`--fresh`, and
  the README/CLI reference lists it (the `cli::command` README tests).
- TUI: `detail_actions` includes `Clone` for master and reviewers;
  `detail_hotkey` and `detail_action_key` agree on its key; the name input
  refuses a duplicate and an invalid label; the confirmed clone calls the
  core with the typed name and chosen tier.
- Mutation-check publication order (insert before writing the spec) against
  the seam test.
- Mutation-check the prompt override (drop the "not the master" clause) and
  the default tier (default to the source's role) against their tests.

## Docs

README agent roster section and the master skill's roster command list
(`setup_assets/skill_master.md`) gain `clank agent clone`.
