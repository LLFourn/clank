# agy-clone-forks-its-conversation

`clank agent clone` (and `clank fork create`) start an agy member fresh
(`fork.rs` `SeedSource::FreshUnforkable`), so the clone loses the source agent's context.
agy can fork a conversation through its ACP server; make agy fork like the other tools.

## Evidence (observed 2026-12-14, agy 1.5.30, scratch workspaces and conversations)

- `agy acp` (a stdio JSON-RPC ACP server clank starts itself) answers `initialize` with
  `agentCapabilities.sessionCapabilities.fork: {}`, and `session/fork`
  `{"sessionId":"<source>","cwd":"<dir>","mcpServers":[]}` answers
  `{"sessionId":"<child>", models, modes, configOptions}`. No authentication, token or
  address from another process is needed.
- The child carries the source's whole history (it recalled a word told to the source and
  the source's last answer). A word told to the child afterwards never reached the source.
- It forks a conversation no agy is running, and one another agy process is running
  mid-turn. A mid-turn fork ends with that turn's prompt unanswered: the child reported the
  source's in-flight request as the last message, with no reply to it.
- A child forked with `cwd` set to another directory, resumed with `agy -r <child>` from
  that directory, reported that directory as its workspace and kept the history.
- Rejected routes: the language server's undocumented `ForkConversation` Connect RPC also
  forks (it needs a non-user-message `forkAtStepIndex`), but needs the CSRF token and address
  agy exports only to commands it runs itself, so clank could use it only from inside the
  source's own shell. The TUI's `/fork` switches the running window to the child, which
  would move the source agent's pane.

## Deliverable

agy forks the way OpenCode's prepared children do (`opencode_fork.rs`):

- `classify_binding` treats an agy binding as `Resume`; `FreshUnforkable` goes, with its
  warning.
- `ForkSpec` carries an agy intent written before `session/fork` is sent, and the child id
  as soon as the reply names it. A request whose answer was lost is never re-sent: the start
  refuses with a recovery route (`clank fork recover` extended to agy), as OpenCode's does.
  A request agy refused before acting clears the intent.
- The ACP call runs the agent's own launch profile (program and env) with `cwd` the clone's
  repo, behind a trait seam in the agy harness module, so unit tests stub it and no test
  starts agy. It is bounded in time, and its child is killed with it.
- Preparation runs at `clank agent start`, under the agent's state lock, outside the roster
  transaction; the child is bound before launch, and the launch resumes it with the
  orientation prompt. A retry after a recorded child reuses it.
- The clone prompt says a request left unanswered at the end of its history belonged to the
  source, not to it.
- `docs/harness-support.toml` records the claims above as observed on agy 1.5.30, with the
  mid-turn fork and single-version observation as `uncertain`.
