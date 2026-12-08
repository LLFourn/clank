# opencode-fork-under-any-profile
# An OpenCode fork prepares under any profile, and an unlaunched fork can be cleared

## Problem

The user, forking an OpenCode agent:

> an OpenCode fork cannot be prepared under a launch profile with
> `--standalone`: `opencode api` would fork in a different session store
> than the one the pane opens. Change the profile with `clank agent config`

and: "I don't seem to be able to clear the session of an opencode agent who
is unbound."

### 1. The profile refusal is stale

`opencode_fork::validate_profile` refuses `--standalone`, `--server` and
`--server=` (called from `agent.rs` in the fork-start path and in
`compose_prepared_opencode`). It dates from c5eaf416, when `opencode api`
ran with no server args. 55e82da6 since gave `Backend` a `server` field
(`server_args(launch)`), and every `opencode api` call already passes it.
`opencode api` takes both flags (`opencode api --help`, 2.1.4:
`--standalone  Run with a private server instead of the background
service`, `--server string`). `session.create` for a standalone agent
already relies on a `--standalone` `opencode api` writing the store the
pane then opens: that is how a standalone OpenCode agent gets its session
today. So the refusal's stated reason ("a different session store") no
longer holds, and it blocks every fork of a standalone or `--server`
agent.

### 2. An unbound agent's pending fork cannot be cleared

The TUI offers Clear session only when the agent is bound
(`detail_actions(.., bound)` in `status_tui/input.rs`, `bound =
agent.session.is_some()`). A fork whose preparation failed leaves the
agent unbound but still carrying its fork intent (the fork spec, plus
any OpenCode preparation request that `opencode_fork` keeps). Every
`clank agent start` retries that intent and fails the same way. The user
has no way to discard it and start fresh, from the TUI or the CLI.

The model: an agent's resumable launch state is its binding **and** any
pending fork intent. "Clear session" means discard that state, so the
next start is fresh. Today the action is keyed on only half of it.

## Change

1. Delete `validate_profile` and its call sites. `Backend.server` is the
   mechanism that keeps preparation and the pane on one backend. Check that
   every `opencode api` call in fork preparation (`session.fork`,
   `session.move`, `session.get`) is given `backend.server`, and test that
   a `--standalone` profile's and a `--server <url>` profile's preparation
   calls carry those args, through the production `Api` call composer (not
   a test-local copy). The
   `standalone` special case in `opencode_session::announce` stays: it is
   about which plugin to arm, not about the store.
   `--server` differs from `--standalone`: a `--standalone` private server
   reads the same on-disk `opencode.db` (`opencode_session::Store::of`), but
   a `--server` store is unreadable locally, so `Api::stored` answers
   `Unknown`. Trace what preparation does with `Unknown` (any step that
   confirms the child by store lookup rather than `session.get`). If a
   `--server` fork cannot be confirmed through the API alone, keep a
   refusal for `--server` only, with that reason, and lift it for
   `--standalone`.
2. Clear session is offered when the agent is bound **or** has a pending
   fork intent. Clearing discards both the binding (as today) and the
   intent (the fork spec and any OpenCode fork request for that agent),
   under the same lock the binding uses. The confirm page says what will
   be discarded (a session, a pending fork, or both). Give the status
   snapshot the pending-intent fact once, as a field the TUI reads, rather
   than having the TUI probe the fork-spec file.
3. The README (around lines 360 and 378) and any book page stop saying
   such profiles are refused; the README says a pending fork can be
   cleared.

## Out of scope

Whether a failed fork should discard its own intent automatically. The
user clears it by hand; nothing here changes what a failed start leaves.

## Acceptance

- A fork of an OpenCode agent whose profile has `--standalone` or
  `--server <url>` prepares, with those args on every `opencode api` call.
- An unbound agent with a pending fork shows Clear session; confirming it
  leaves no fork spec and no fork request, and the next `clank agent
  start` launches a fresh session.
- A bound agent's Clear session behaves as before.
- Tests for each touched module pass (`opencode_fork`, `opencode_session`,
  `status_tui`, `fork`), then the whole `-p clank --lib` suite with the
  session identity variables cleared.
