# an-agent-start-takes-or-says-why
# An agent start takes, or says exactly why not

## The complaint

`ag` in quantum ran
`clank spawn /tmp/rsr-qp-cleanroom-claude --agent claude --seed … --brief … --until reply --expect 1h`.
The Claude agent's process came up but never bound (`claude → unbound`
in `clank status`), so its queued plan was never delivered. `ag` was
left attending it for an hour, and nobody was told anything. The user's
requirement: spawning and starting an agent must just work. Where the
start finds a problem it can fix (no git repo, hooks missing from the
store the agent will use, an untrusted directory, …), it fixes it. Where
it can't, it says exactly what is wrong, at once, to whoever started it.

## Cause of this instance (observed)

- The pane's `claude` process has `CLAUDE_CONFIG_DIR=` (empty) in its
  environment. Neither the TUI nor the monitor has it.
- Claude Code 2.1.353 resolves an empty CLAUDE_CONFIG_DIR as a relative
  path, i.e. the cwd. Its whole config landed in the repo root:
  `history.jsonl`, `projects/-private-tmp-rsr-qp-cleanroom-claude/<session>.jsonl`,
  `sessions/`, `plugins/`, `skills/`, `state/`, `backups/`. Nothing went
  to `~/.claude/projects`. With no `settings.json` there, clank's hooks
  never ran, so the session never bound.
  - An earlier clean-room (`-private-tmp-somos-cleanroom-claude` under
    `~/.claude/projects`) did land in the right store. So Claude's
    handling of the empty value changed under us.
- The empty value is clank's. `LaunchStore::pin`
  (crates/cli/src/cli/setup.rs ~610) inserts `CLAUDE_CONFIG_DIR = ""`
  for a non-custom Claude store. `resolve_provider_root` assumes
  "Claude does the same" as codex and treats empty as unset.
- `pin` runs on EVERY Claude agent launch (agent.rs ~667, plus
  session_holder.rs ~149 and setup.rs ~2291). So every Claude agent
  clank starts on the default store now runs on a cwd-relative store: no
  user settings, hooks, memory or auth, and it never binds.

## Why the tests did not catch it

- Every store test asserts clank's own belief: an empty value means the
  default store. `a_query_asks_the_store_the_launch_resolves` asserts
  that the empty value is what gets set.
- Nothing checks what the real tool does with the environment clank
  hands it. Nothing checks after a launch that the agent actually came
  up where clank thinks it did.
- The assumption lived in a comment, and the tool's behaviour changed
  under it.

This plan fixes all three: the belief, the missing observation, and the
silence.

## The model

### 1. The default store is the ABSENCE of the variable

The launch environment needs a typed override, `Set(value)` or `Unset`.
`exec` builds the child with `Command::envs` (agent.rs ~1726), so
`env_remove` is available. No empty-string sentinel may survive as a
meaning anywhere:
- `pin`;
- `resolve_provider_root`'s empty filter;
- `provider_launch_paths`;
- `ClaudeQuery::of_agent` (session_holder.rs);
- the fork.rs / agent_bind.rs / session_probe.rs readers;
- doctor.

A user's own `launch.env` with `CLAUDE_CONFIG_DIR: ""` is refused at
config load, with a message, or normalised to Unset; say which.

Treat codex the same way unless current codex's handling of an empty
CODEX_HOME is verified. Sweep every reader of these variables (memory:
sweep the belief, not the wording).

### 2. Preflight: repair what can be repaired, before launch

One preflight on the start path, the one `clank agent start` runs (and
therefore spawn, panes and reopen too). It checks each precondition the
agent needs, repairs the ones that can be repaired safely, and refuses
the rest with a specific message. Enumerate the preconditions from what
a start actually depends on; don't guess. At least:
- the repo is a git repo (`git_plumbing::init_repo` when it isn't, if
  it is a directory clank owns or was asked to start in);
- clank's hooks are installed in the store the child WILL use (setup
  for that store), whatever store that is;
- trust is prepared (claude_trust, codex trust);
- the roster entry is consistent with the tool.

Each repair is idempotent and reported in one line. A precondition that
can't be repaired is a refusal before launch, never a launch that comes
up broken.

### 3. Postflight: a start is not done until the agent checks in

Check-in machinery already exists for resumes: `arm_resume`,
`resume_checked_in`, `CHECK_IN_WITHIN` in agent_store.rs. Every start
should be armed the same way, fresh starts included.
- Clank expects the agent to bind within the window.
- If it doesn't, clank diagnoses rather than going quiet. It looks for
  the session where the tool actually put it. A transcript under the
  repo, or any store other than the expected one, names the store
  mismatch. Also cover a process that exited, a pane that never opened,
  and a hook that never fired.
- The diagnosis surfaces in `clank status` (not just "unbound") and to
  whoever started it. For `clank spawn … --until reply`, the spawner's
  attendance gets a failure item naming the cause instead of waiting
  out `--expect`.
- Event-driven where the machinery allows. A bounded check-in window is
  the contract, not a polling loop.

### 4. A contract check against the real tool

Add a way to verify clank's beliefs about the INSTALLED tool's
environment handling: the store that a given environment selects. It
must not spend tokens or need auth. Find a real, cheap probe of where
the tool resolves its config. If there is none, verify from the
evidence the tool leaves, as postflight does. Put it in `clank doctor`
(and `clank setup`), so that a tool update which breaks the belief is
reported by doctor rather than discovered by an unbound agent. Not in
the unit suite: no test spawns clank or a real claude.

## Acceptance

- **Composed launch:** a unit test on the launch `exec` consumes. A
  Claude agent on the default store, with an inherited
  CLAUDE_CONFIG_DIR, yields a child env WITHOUT the variable. Assert on
  the `Command` (`get_envs` shows the removal). A custom store yields its
  absolute path. Mutation: put back the empty insert.
- **Store resolution:** tests updated to Unset and still agreeing with
  the launch.
- **Preflight:** tests for each repair (no git repo → initialised;
  hooks missing in the target store → installed; already-fine → no
  change, no output) and for each refusal.
- **Postflight:** a test drives a start whose session lands in the wrong
  store, using a fake tool session file placed by the test. It asserts
  that status and the spawner's attendance name that cause within the
  window. Mutation: drop the diagnosis, and drop the arming for fresh
  starts.
- **Doctor:** reports a mismatched belief. Test it with an injected
  probe result.
- **Test discipline:** targeted tests only (`-p clank --lib` modules
  touched, then the whole `-p clank --lib`; `--test it <module>::` with
  CLAUDE_CODE_SESSION_ID / CLANK_AGENT / CLAUDE_CODE_SESSION_ATTENDED
  cleared). Never run anything workspace-wide. No test spawns the clank
  binary or a real tool.
- **Docs:** README/book describe the preflight repairs and the
  postflight diagnosis.

## Out of scope

The already-started cleanroom agent itself. After this lands, `clank
agent start` restarts it on the right store. Its stray cwd-relative
config files are for the user to delete.
