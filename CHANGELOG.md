# Changelog

All notable changes to clank are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and clank uses
[semantic versioning](https://semver.org/). Releases are tagged
`v<version>`.

## [Unreleased]

## [0.6.0]

Released 2026-12-21.

agy's permission dialog becomes a question clank sees and the remote can
answer, and `clank setup` lets agy run clank's own commands without asking.
The remote gains terminal history, LaTeX, and failures it can read, and a
TUI kept up for its remote after an install keeps its chat working. A
commit's files open from the TUI, and an agent start repairs what it can or
says why it did not take. Codex 0.174 and newer read as a prompt again, so
nudges and typed sends reach them. The monitor protocol stays 31,
the remote control protocol 2, and no stored state changed shape, so
nothing needs rebinding. Read Upgrading before installing.

### Breaking

- None. The monitor protocol (31) and the remote control protocol (2) are
  as in 0.5.0, and every new stored field is optional.

### Added

- agy's `Run this command?` permission dialog is a question. clank reads it
  from the agent's pane and ties it to the call agy recorded, so `clank
  status`, the TUI and recovery show the agent as asking, with or without a
  remote open, until agy records what became of the command. The remote
  shows the whole command and answers `Yes, run command` or `No, cancel`;
  the always-allow choices stay in the terminal. Ordinary chat is refused
  while the dialog covers the input. Observed on agy 1.6.1.
- `clank setup` adds `command(clank)` to `permissions.allow` in agy's
  `~/.gemini/antigravity-cli/settings.json`, so agy runs clank's commands,
  multi-line messages included, without asking. It refuses if a `deny` or
  `ask` rule there names clank, rather than allow what you restricted.
  `clank doctor` checks the rule.
- The remote's terminal view reads the pane's history: reaching the top, or
  its button, fetches up to 1000 lines (256 KiB) of zellij's scrollback for
  that pane. A repaint keeps a reader's place, and a follower stays at the
  bottom.
- The remote, and clank's HTML pages, render LaTeX math (`$…$`, `$$…$$`,
  `\(…\)`, `\[…\]`) to MathML on the server, with no script or font. Code
  never renders math, and a formula that does not convert shows its source.
- A commit's page in `clank tui` lets you move onto one of its files and
  press Enter to open it in a floating zellij pane: the worktree's file, or
  a read-only copy of the commit's version when the worktree no longer has
  it. Markdown opens in `glow` or `mdcat`, or else as a page in your
  browser; anything else in `$VISUAL`, `$EDITOR`, or the first of `nvim`,
  `vim`, `nano` and `vi`. The `open.<ext>` config key (an argv list per
  extension) chooses the program; an entry naming no program is refused.
- The remote page's `newer clank installed` notice can be dismissed; it
  shows again when what the stale TUI still takes changes.
- An agent start repairs what it can before launching, saying each repair:
  a directory in no git repository gets one, clank's hooks are installed in
  the store the tool will use, and the tool's trust is recorded for the
  repository. What it cannot repair refuses the start. A Claude start then
  awaits its session's check-in for 60 seconds; past that, or when the exec
  fails, `clank status` says why it did not start, and an agent attending
  the repository is told once.

### Changed

- A person's order from the remote is typed and submitted whatever the
  agent's screen shows: an unreadable screen, a harness clank has no reader
  for, or a draft (appended to). Only shell mode holds it, and an agy
  permission dialog, which is answered from the remote instead; clank leaves
  shell mode with Ctrl+U then Backspace and types once the input is back,
  otherwise nothing is typed and the outcome is unknown. Automatic typing
  (nudges, wakes, recovery) keeps its empty-input rule.
- A TUI kept up after an install because it hosts the remote still carries
  its person's chat and Stop to the agents, and its page stays current.
  Everything else it is asked for is refused until it is restarted, and the
  page says so, and what restarting costs.
- clank answers its own remote failures with statuses a Cloudflare tunnel
  passes through: a refusal is a JSON 409, an unknown outcome a JSON 500
  (`code: outcome_unknown`). The page calls a message not sent only on
  clank's own refusal; any other failure (a proxy's error page, a lost
  response) is an unknown outcome in one line, naming what to check, with
  the draft kept. Sends, block answers, queue, stash, reopen and the rest
  read failures the same way. Status lines are clamped to two lines.
- A recovery send clank held back records why (a non-empty input, shell
  mode, an unreadable screen, a block, a question, …), and the escalation
  names the latest reason instead of "its recovery transport never
  answered".
- On macOS, building clank from this checkout packs debuginfo
  (`.cargo/config.toml`), so rebuilds stop leaking object files into
  `target/`. A `RUSTFLAGS` variable replaces that setting; add
  `-Csplit-debuginfo=packed` to it.
- The hidden `--automatic` flag on `clank wait`, which 0.5.0 said would go in
  this release, stays accepted and ignored for one more: agy and Grok
  conversations started before 0.5.0 still ask for it.

### Fixed

- A Claude start whose launch used the default store set
  `CLAUDE_CONFIG_DIR` empty, and Claude Code 2.1.353 then kept its config and
  transcript in the working directory, away from clank's hooks, so the agent
  never bound. The default store is now the variable unset.
- Codex 0.174 and newer draw their input between two rules inside zellij,
  which clank read as unreadable, so nudges, wakes and recovery's typed
  sends into those panes were refused. clank reads both layouts.
- No typed send into Codex was ever confirmed: clank looked for a record
  Codex does not write. It now reads Codex's `UserMessage` item, and the
  repeated-wake count reads Codex's records too.
- A remote page opened for the first time after `clank remote on` stayed on
  "Waiting for this session…" through a quick tunnel until reloaded.
- A remote transcript opened away from the bottom and jumped while being
  read; only the reader's scrolling now decides whether it follows. A page
  woken on a phone is placed from where the reader was, and the terminal
  view keeps its place without the browser's scroll anchoring.
- A successful block answer on the remote no longer wipes the drafts of
  other blocks.

### Upgrading from v0.5.0

- Run `clank setup` to add agy's `command(clank)` rule (if you use agy) and
  refresh the OpenCode plugin. If it refuses over a `deny` or `ask` rule
  for clank in agy's `settings.json`, remove that rule or keep answering
  agy's prompts. Restart an agy agent that was running before setup to load
  the rule reliably: agy does not re-read rules given with `--settings`, and
  whether a running agy re-reads the global `settings.json` was not tested.
- Monitors, background `clank wait`s, hooks and `clank status --watch` move
  to the new build by themselves, as in 0.5.0; asking from an agy dialog
  with no remote open comes with the new monitor. A TUI hosting a remote
  stays on 0.5.0 until you quit it and run `clank tui` again, and 0.5.0's
  code refuses every send from its remote once a newer build is installed
  and does nothing else until restarted. Restart it; a quick tunnel comes back at
  a new address, so link your browser again (`clank remote link`). Running
  Claude, Codex and agy agents need no restart for anything else.
- Codex 0.169 and 0.172 draw their input inside zellij with neither rules
  nor a band, which clank cannot bound, so automatic typing into them is
  still refused. Use Codex 0.174 or newer for nudges and recovery.
- No agent needs rebinding. Agent config, the roster, bindings and agent
  state, the inbox, question state and recovery episodes read as 0.5.0
  wrote them: the start attempt and a recovery attempt's reason are
  optional fields, and `open` in the config is optional.

### Platform and verification notes

- Platforms, packaging and licence are as in 0.5.0.
- The remote's phone fixes (terminal history, scrolling, waking from sleep,
  dismissing the notice, error display) were checked in Chromium, and
  WebKit for the first-page fix, not on a real iPhone; the iOS cause of the
  wake-from-sleep jump is not proven. agy's dialog observation is tested
  against captured screens, never a live zellij. Clean-account,
  installed-harness acceptance walks are still not recorded as passed for
  any harness.

## [0.5.0]

Released 2026-12-18.

Google's Antigravity CLI, `agy`, joins Claude Code, Codex, Grok and OpenCode
as an agent tool, and a master can now start, attend and tear down child
teams of its own. The monitor protocol moves from 25 to 31, so a monitor and
its clients must run the same build; long-lived processes move to the new
build by themselves. No stored state changed shape, so no agent needs
rebinding. On macOS, the remote signs every browser out once. Read Breaking
and Upgrading before installing.

### Breaking

- The monitor protocol is 31 (0.4.0 speaks 25), so a monitor and its
  clients from different releases do not serve each other: a client of this
  build replaces a 0.4.0 monitor, and a 0.4.0 client is declined by a 0.5.0
  monitor.
- `clank feedback write --author <agent>` from a session bound to a
  different agent is refused as a mistake, naming both labels. `--author`
  may now be left out (see Changed).
- A `clank wait` run inside an agy or Grok session is that session's
  automatic wait, whoever typed it. With auto mode off it exits at once
  instead of waiting manually; run a manual wait outside the session, or use
  `--peek`, `--for` or `--die-with-owner`. The hidden `--automatic` flag is
  accepted and ignored for this release, since live conversations still ask
  for it, and goes in the next.

### Added

- agy (Google's Antigravity CLI) is an agent tool: `clank agent add --tool
  agy`, `clank agent start` and `clank open` launch it, under a launch
  profile like any other tool's. `clank setup` installs a hook named `clank` in
  `~/.gemini/config/hooks.json`, beside any of yours, and the skills under
  `~/.gemini/config`. Its SessionStart binds the conversation
  (`ANTIGRAVITY_CONVERSATION_ID`); its Stop hands off at once, asking the
  agent for a background `clank wait` run outside agy's sandbox, whose exit
  wakes the agent in a fresh execution, so review rounds do not spend agy's
  ten-continuation cap. A wake fits agy's output limit; an item too long for
  one is hinted with the `clank block read` or `clank events read` that
  delivers it. clank reads agy's transcript for its turns (`INTERRUPTED`
  after Esc on a running command), its last model, and the web remote's
  conversation view. It reads agy's input line, so an unreachable agy is
  nudged by typing into an empty prompt and confirmed from its record, never
  over a draft or `!` shell mode. A Stop past the continuation cap is left
  alone and `clank status` says `waiting for you · agy's continuation cap`.
  `clank agent clone` and `clank fork create` fork an agy conversation
  through `agy acp`, keeping its history. agy is listed as not yet tested;
  what was observed, on agy 1.5.25 to 1.5.31, is in
  `docs/harness-support.toml`.
- `clank attend --child <dir> [--until commit|reply|finished]` attends
  another clank repository, so an agent orchestrating child teams waits
  on all of them with its one wait instead of a background
  `clank wait --for` per child and timers polling their status. The
  parent's monitor watches each child and tells the agent, as a message in
  its own inbox, when the child commits (the default) or finishes a plan
  after the declaration, which ends the attendance; a reply from one of
  the child's agents ends a `reply` attendance by itself. Each stall the
  child shows (an agent past its deadline or unreachable, its monitor not
  running, a block waiting for a person) is told once while the
  attendance stands.
- `clank spawn <dir> (--agent <name> | --tool <tool>) --seed <file>…
  --brief <file>` creates a clean-room team repository in one command:
  it checks everything first, commits only the seed files as the baseline,
  rosters one fresh master (`--model`/`--effort` pin it), queues the brief
  with a route for its reply, attends the new team (`--until reply` by
  default) and opens it. Rerunning it finishes a spawn that stopped part
  way, without a second brief.
- `clank close --repo <dir>` stops a repository's team through what clank
  owns: its TUI, the panes clank launched for it, then its monitor. What it
  cannot prove gone keeps the monitor running and refuses removal. Sessions
  stay bound, so `clank open` resumes them. `--rm` then deletes a fork that
  `clank fork create` recorded making, or any other repository with
  `--yes`; it refuses symlinks, `/`, your home and the caller's own tree.
  `clank fork create` now records worktree forks too.
- `clank agent bind <agent> --session <id>` binds an agent to a session
  found in the store its launch uses, without a pane and without reading the
  caller's own session variables (`--force` for OpenCode's unreadable
  store).
- `clank agent clone <from> <name> [--review <tier>] [--fresh]` copies an
  agent into a new roster entry with its launch profile, pins and
  description, and a fork of its session that is told it is `<name>` (and,
  for a master's clone, not the master). It is a standby unless `--review`
  says otherwise. The TUI's agent page has a Clone action.
- `--model` and `--effort` pin an agent's model and reasoning effort on
  `clank agent add`, `clank agent config` (`--clear-model`, `--clear-effort`)
  and `clank team agent add`, passed in each tool's own flag on fresh,
  resumed and forked starts. OpenCode takes neither, and a pin beside tool
  arguments that already choose the same setting is refused. `clank agent
  list` (a MODEL column), `clank status` and the TUI show the pin beside the
  model the bound session last recorded, and act on neither.

### Changed

- `clank feedback write` attributes a verdict to the calling session's
  bound agent when `--author` is left out (or to `CLANK_AGENT` outside a
  session). With no session, an unbound one, or a binding that cannot be
  read, it is refused rather than guessed.
- Enter on an agent's row in `clank tui` opens the agent's page even while
  it asks a question; the question is answered from its line in the
  timeline.
- Every OpenCode process clank starts disables OpenCode 2.1.4's
  `location_idle_timeout`, merged into the profile's or inherited
  `OPENCODE_CONFIG_CONTENT`, so an OpenCode agent idle for an hour no longer
  unloads clank's plugin and goes deaf. `clank agent start --print` and
  `clank doctor` say whether a launch disables it.
- An OpenCode agent whose profile uses `--standalone` or `--server` can be
  forked. A pending fork that failed is shown on the agent's status row,
  and the TUI's Clear session discards it as well as a binding.
- The remote token is kept in `~/.clank/remote-token` (mode 0600) on
  macOS too; the login keychain is no longer read or written. A keychain
  read by a newly installed clank waited on a macOS prompt, and the
  remote stopped answering until someone at the Mac answered it. The
  remote server also does all its store work off its request threads.

### Fixed

- An agy or Grok agent attending work (`clank attend`, `clank run`) while
  owed work it had already been shown no longer loops: its background
  `clank wait` is handed only work its session has not received, as a
  parked Claude Stop is, so it stays parked instead of returning at once
  and being asked for again. The wait also carries a check-in that falls
  due while the agent idles on it, and reports back to the monitor what of
  each wake it printed: work or check-ins agy's output limit left out stay
  owed to the next wait. A manual wait in such a session (`--die-with-owner`,
  `--peek`, `--for`) is served its items as before.
- A Codex session whose rollout Codex has compressed (`.jsonl.zst`) is
  found: `clank agent bind` refused it, and fork and clone started fresh
  instead of forking it. Its model reads `unknown`, with the reason.
- clank looks for a Codex agent's sessions in the store its launch uses:
  `CODEX_HOME` from its launch profile, a relative one resolved in the
  repository rather than the caller's directory, and an empty one ignored,
  as Codex ignores it. Binding, forking, cloning and the model shown no
  longer disagree about where the session is.
- A command source's reply handler or `receipt_command` that exits non-zero
  without reading its request is reported with its exit status and stderr,
  not as `Broken pipe`.

### Upgrading from v0.4.0

- Run `clank setup` to install agy's hook if you use agy, and to refresh the
  skills and the OpenCode plugin for every tool. An OpenCode process already
  running, a shared server included, keeps the plugin it loaded and
  OpenCode's 60-minute idle unload until it is restarted: quit OpenCode
  agents and start them again so they do not go deaf when idle. A shared
  server keeps the setting of whatever started it; `clank agent start
  --print` and `clank doctor` say which applies.
- Monitors, background `clank wait`s, hooks and `clank status --watch` move
  to the new build by themselves once it is installed: a 0.4.0 monitor
  retires on the replacement or at the first 0.5.0 client, and a running
  wait re-executes as the installed build. So does a TUI, unless it is
  hosting a remote session or you are typing in it: then it shows `newer
  clank installed · restart to upgrade` and does nothing until you quit it
  and run `clank tui` again. Install one build for every agent of a
  repository: a second, older `clank` on some agent's `PATH` is declined by
  the new monitor.
- No agent needs rebinding. Agent config, the roster, bindings and agent
  state, the inbox, and fork records read as written by 0.4.0: the new
  fields (model and effort pins, child attendances, the fork request) are
  optional, and a pending OpenCode fork recorded by 0.4.0 is still read.
- On macOS, the first remote start finds no token file, makes a new
  token and signs every browser out. The TUI's remote row and
  `clank remote status` say so; `clank remote link` signs a browser
  back in, or paste the new token from the TUI's remote page. The old
  keychain item (`clank-remote`) is left in place; delete it with
  Keychain Access if you like.

### Platform and verification notes

- Platforms, packaging and licence are as in 0.4.0: macOS and Linux, arm64
  and x86_64; Linux binaries are static musl and need Linux 5.3 or newer;
  macOS binaries are unsigned and not notarized.
- Clean-account, installed-harness acceptance walks are still not recorded
  as passed for any harness, agy included.

## [0.4.0]

Released 2026-12-02.

`clank user-command` no longer takes a key or a signature, so a site that
sends signed requests must change before its commands run again. Nothing
else needs migrating and no agent needs rebinding: read Breaking and
Upgrading before installing.

### Breaking

- `clank user-command submit` reads a plain request from stdin,
  `{repo, agent, session, id, command}`, with no `v`, `tool`, `issued_at`
  or `expires_at`. A signed envelope (`{request, sig}`) is refused as
  malformed and files nothing. `trust-key`, `untrust-key` and `keys` are
  removed, and `submit` and `status` no longer print `key` or `key_name`.
  The `user_command` section of `~/.clank/config.json` is no longer read;
  it is left as written. A request not typed within ten minutes of its
  admission is refused as `expired`, rather than at a site-chosen
  `expires_at`.
- Requests an older clank filed under `~/.clank/user-commands/` are never
  typed. One still waiting is refused at its next use ("filed by an older
  clank in a form this one does not type; it needs a new request"), one
  left `dispatching` is recorded `unconfirmed`, and finished ones stay as
  they were. Their ids stay taken: a new submit under one of them is
  refused.

### Added

- User commands are delivered. Until now every request was refused at
  dispatch, pending evidence of how Claude Code's bash mode behaves; that
  evidence is now recorded against Claude Code 2.1.308. A command longer
  than 2000 characters is refused at dispatch, because longer lines lost
  part of their text. This is a convenience, not a security boundary:
  every agent and the site run as the same Unix user.

### Changed

- The master cannot raise a block while the repo is idle (no active plan,
  nothing queued), since there is no review cycle to pause. `clank block
  ask` from the master, `--permission` included, is refused with that
  reason and writes nothing; ask in the turn or reply with `clank send`. A
  person at a shell with no agent identity can still ask.
- A command source that keeps failing is no longer stopped for good. After
  three runs in a row each shorter than a minute it is reported to its
  agent once, then restarted after 30s, twice as long each time after, up
  to 5m, until a run lasts a minute. `clank status` and the TUI show it as
  `failing: <n> times in a row; its last run …; retrying in …`, and `r` on
  its page restarts it at once.
- The status TUI puts an attended wait's time first:
  `⌛ 3m/5m · <subject> · pid 123` on the agent row, the agent page and
  the wait page. When the row is too narrow the pid goes first, then the
  time; the subject is kept.
- An agent with no session bound reads `unbound` in the roster, not
  `unknown`.
- `clank agent start` has OpenCode create an OpenCode agent's session
  (`opencode api session.create`, under the profile's executable,
  environment and server flags) and binds the id OpenCode returns, instead
  of choosing an id itself.

### Fixed

- An OpenCode agent was bound to a session OpenCode never stored: OpenCode
  2.1.4 creates no session for a `--session` id it lacks until a prompt is
  submitted. The agent reported no turns, its status read `its record
  cannot be read`, and every later start resumed the same dead id. A start
  whose bound session OpenCode's store does not have now binds a new one
  and says so. `clank doctor` says the binding names a session OpenCode
  does not have and that `clank agent start <label>` replaces it, instead
  of blaming the plugin.
- Through a shared OpenCode server (the background service or
  `--server`), the plugin starts a new agent's wait even when the server
  saw the session before clank bound it.
- Clank reads the transcript of a Claude agent whose working directory
  holds anything other than letters, digits, `-` and `/`, such as every
  agent in a `.clank/worktrees/<name>` checkout or a path with `_`. These
  agents showed `unknown · not nudged: its record cannot be read`, and
  recovery never saw their stalled or failed turns.

### Upgrading from v0.3.0

- A site calling `clank user-command submit` must send the plain
  `{repo, agent, session, id, command}` request instead of a signed
  envelope; it needs no key, and none is trusted. A request filed before
  the upgrade will not run: submit it again under a new id. The
  `user_command` section of `~/.clank/config.json` can be deleted.
- Run `clank setup` to install the new OpenCode plugin and refresh the
  skills. An OpenCode process already running, a shared server included,
  keeps the plugin it loaded until it is restarted.
- The monitor protocol is still 25 and agent state is stored as in 0.3.0,
  so upgrading unbinds no agent. Monitors, background `clank wait`s, hooks
  and `clank status --watch` move to the new build by themselves once it
  is installed, and so does a TUI, unless it is hosting a remote session
  or you are typing in it: then it shows `newer clank installed · restart
  to upgrade` and does nothing until you quit it and run `clank tui` again.
- The only rebind is for an OpenCode agent bound to a session OpenCode does
  not have, which `clank doctor` now reports: run `clank agent start
  <label>` and it binds a new one. A Claude agent in a worktree needs
  nothing; the replaced monitor reads its transcript.

### Platform and verification notes

- Platforms, packaging and licence are as in 0.3.0: macOS and Linux, arm64
  and x86_64; Linux binaries are static musl and need Linux 5.3 or newer;
  macOS binaries are unsigned and not notarized.
- Clean-account, installed-harness acceptance walks are still not recorded
  as passed for any harness.

## [0.3.0]

Released 2026-11-19.

This release changes what clank stores about each agent and how its monitor
talks to clients, with no migration from v0.2.0: read Breaking and Upgrading
before installing it over a running team.

### Breaking

- An agent's runtime state is one file, `.clank/agents/<label>/state.json`:
  the session bound to it, the monitor's turn record, its questions, its
  recovery episode and attempt numbers, what reached it and what status
  shows of it. `config.json` holds only what you set. Nothing is migrated:
  after upgrading every agent is unbound and its hooks go quiet, so restart
  every agent (a pane `clank open` launched binds again as it starts).
  `turn.json`, `question.json`, `recovery.json`, `recovery-issued.json`,
  `delivered.json`, `ledger.json`, `binding.lock` and `question.lock` are no
  longer read or written and can be deleted, with the long-dead
  `repeat.json`, `repeat.lock` and `attending.holder`, as can a `session`,
  `resume_pending` or `outage_notified` left in an agent's `config.json`.
- The monitor protocol is 25. v0.2.0 speaks 23 and the development builds
  since it speak 24, so they and this release do not serve each other: a newer
  client replaces an older monitor, and an older client is declined. Restart
  agents still running an older binary after upgrading. Protocol 25 names the
  producer of a source restart, and of each source in the published sources
  account, as a tagged value rather than its display name: an agent labelled
  `watch:1` and repository watch 1 are no longer confused. A sources account
  written by an older monitor reads as unreadable until that monitor is
  replaced.
- Blocks left in the per-agent layout (`.clank/agents/<label>/blocks`,
  `unblocks` and `blocks.lock`) are no longer migrated or read. Ask any that
  are still pending again; the old directories and `.clank/block-migration.json`
  can be deleted. `clank block migrate` is removed.
- Messages left in an old per-agent file inbox (`.clank/agents/<label>/inbox/`)
  are no longer moved into the event log. Read or delete them before
  upgrading; the directory can be deleted.
- A block's answer is delivered best effort and then deleted, not kept.
  Once the wake carrying it is emitted, the question, answer, creator and
  attempt files are removed, and no later session or master is shown it
  again; nothing records which session received it. A submitted
  `block answer --nudge`, or `block answer --delivered`, deletes it the same
  way. `clank block list` no longer shows delivered decisions, and
  `clank block clean` is removed. Asking a name whose question still exists,
  pending or answered and undelivered, is refused. Answers already recorded
  are delivered once more after upgrading, and `.received` files are no
  longer read and can be deleted.
- Only the master raises a block. `clank block ask` from a reviewer or any
  other agent, `--permission` included, is refused before anything is
  written: a reviewer is told to write REQUEST_CHANGES so the master can
  raise it, anyone else to `clank send --master`. A person at a shell with
  no agent identity can still ask. An identity that fails to resolve (a bad
  session variable, an unbound session) is refused rather than taken for a
  person. Reviewer and standby wakes no longer suggest `clank block ask`.

### Added

- `clank remote link` prints a fresh one-time login link for the repo's
  remote, the one the TUI's remote page shows, alone on stdout. Whoever
  reads that output can log in, an agent included. It does not switch the
  remote on; when the remote is off it says to run `clank remote on` first.
- Codex and OpenCode agents are told when a `clank run` they started ends:
  a parked agent is woken at once, and one that is busy hears at its next
  Stop. Clank does not know the run's exit status, so the notice asks the
  agent to collect the result where it started the run. Claude Code and
  Grok report the end themselves and get nothing extra. A bare
  `clank attend` still stands until cleared and checks in at `--expect`.
- `clank doctor` has a "harness fixtures" section. It warns when an
  installed harness's version differs from the one clank's recorded hook
  payloads came from. No recording yet names its version, so an installed
  Claude Code or Codex currently reports this warning; it is advisory.
- The TUI can be told to try again where a failure is waiting on you: `m`
  in the log attempts a monitor when none could be attached, `s` retries a
  failed status rebuild and `w` watches the installation again. A stalled
  pane in the remote browser view has a retry button.

### Changed

- Agent pane titles name their repo: `<glyph> <label> · <repo>`, for example
  `💤 codex · clankstack`, so zellij's pane list tells apart same-named
  agents of different repos in one session. `<repo>` is the base name of the
  repo's tab. Panes opened by older builds are still found and are retitled
  once a TUI of this build is running. The TUI also retitles panes it
  previously missed.
- No more polling except GitHub's. Retries that ran on a timer with no end
  now wait for an event that can end the failure, and give up and report it
  by a fixed deadline when none comes:
  - a `clank wait`, hook or TUI with no monitor waits for the repository's
    lease to be released, a monitor to start, an installation or a config
    file change, instead of retrying every few seconds. A wait whose
    session was already told of the outage stays parked quietly until one
    of those happens;
  - recovery no longer re-looks at a stalled agent every minute; it acts
    when something it waits on moves, and a recovery that cannot proceed is
    shown in `clank status` after its deadline;
  - timers that cannot be written, failed status rebuilds, failed
    self-replacement after an install, failing command sources, the remote
    bridge's reconnect and the remote host's session checks wait on their
    cause, not a backoff.
- The monitor never waits on a lock another clank process holds (an agent's
  state, blocks, event logs, the ingest lease). A held lock delays only the
  work that needs it, and serving every other agent goes on.
- Claude Code shows an `AskUserQuestion` prompt at once: the question hook
  no longer waits for a monitor to start before answering, and it no longer
  prints a routing error for permission requests.
- The agent detail menu always offers `reopen pane` when the agent's zellij
  session can be found, whatever the pane's last known state. Choosing it on
  a live pane says it is already open. When no session can be found the
  page says why.
- Watches: adding or retargeting a watch that would give an agent two
  producers of the same source is refused, naming the other one, and
  `clank events watch retarget` or `transfer` to an agent not on the roster
  is refused. A master change is never refused because of watches; where
  it creates a duplicate, one producer hosts, the other ingests nothing new
  while its existing events stay owed, and `clank status` reports which
  won.
- Documentation, skills and `clank run --help` say per harness who reports
  a background run's end, rather than promising that every harness does.

### Fixed

- After a machine sleeps, `clank status` no longer reports a GitHub source
  as failing ("no completed poll for 20h") while it polls normally. Poll
  times are wall-clock times.
- A Grok Stop that the monitor answers late arms Grok's background wait
  instead of leaving the agent stranded until someone steps in.
- `clank open`, `clank as`, the TUI and the remote view work outside zellij
  when the shell's ancestry cannot be read, as in a new Ghostty window on
  macOS. Inside zellij an unreadable ancestry no longer stops `clank open`
  either. The TUI no longer claims "no Zellij session found" before its
  first listing.
- An agent labelled like a watch (`watch:1`) can read and acknowledge its
  own events and is not confused with repository watch 1.
- A rebound master is no longer shown every uncleaned block answer again,
  one per turn.
- An agent with no `config.json`, on the defaults, is bound, recoverable and
  healthy in `clank doctor`.
- A held block, event-log, inbox or agent lock can no longer stall the
  monitor for every agent in the repository.

### Upgrading from v0.2.0

- After upgrading every agent is unbound: its session was stored in a file
  this release no longer reads. Restart each agent (a pane `clank open`
  launched binds again as it starts), or run `clank as <label>` inside the
  agent's session.
- Restart TUIs, monitors and anything else still on the older build. An
  older monitor is replaced by the first client of this build; an older
  client is declined. `clank remote` commands tell you to restart a TUI of
  the older build, whose remote-control protocol they no longer speak.
  Agent panes take their new `<label> · <repo>` titles once the TUI is
  restarted.
- Run `clank setup` to refresh the installed skills and hooks; `clank doctor`
  reports the ones an older setup wrote.
- Before upgrading, read or delete messages left in an old per-agent inbox.
  After upgrading, ask again any block that was still pending in the
  per-agent layout.

### Platform and verification notes

- Platforms, packaging and licence are as in 0.2.0: macOS and Linux, arm64
  and x86_64; Linux binaries are static musl and need Linux 5.3 or newer;
  macOS binaries are unsigned and not notarized.
- Clean-account, installed-harness acceptance walks are still not recorded
  as passed for any harness.

### Missing from the 0.2.0 notes

Two changes landed in v0.2.0 after its notes were written.

- A hook whose monitor cannot be reached, or does not answer before the hook
  must, no longer wakes the agent with an outage notice. It emits a diagnostic
  and leaves pending work undelivered (Grok's Stop asks for its background
  wait instead), so automatic progress can stop until a monitor is available
  and a new hook or wait runs. A background `clank wait`
  fails once per outage with `clank cannot start its monitor: …`; a later wait
  of the same session retries quietly until a monitor serves it, which ends
  the outage.
- Grok's native hooks (`hooks/clank.json`) run with a 30-second timeout rather
  than 5, to fit the monitor exchange and the hook's cleanup. A file written by
  an earlier build reports as drifted: `clank doctor` flags it, and an
  automatic Grok agent will not launch, until `clank setup` (with
  `--grok-agent <label> --repo <repo>` for an agent's own Grok home) rewrites it.

## [0.2.0]

The first published release of clank. The previous `0.1.0` version identified
development builds; there was no published v0.1.0 release.

clank runs a team of coding agents in one repository: one master and any number
of reviewers, each in its own terminal pane. They work from committed plans,
review each other's commits, and hand work over through their harness's Stop hook.

### Added

- Integration with Claude Code, Codex, Grok and OpenCode, with agent panes opened
  by `clank open` in zellij.
- A plan and review workflow: queue, promote, stash, restore and finish plans;
  review verdicts gate progress, and finishing records and squashes the plan.
- A terminal dashboard for agents, plans, history and event sources, with optional
  remote browser access through a Cloudflare tunnel.
- GitHub, command and timer event sources. Repository watches target the master
  by default and follow role changes; explicitly named agents remain supported.
- Background-work attendance and check-ins, with delivery receipts and recovery
  for work that has not reached an agent.
- Repository-owned human questions. `clank block list` keeps answers inspectable;
  answer delivery follows the current master, including across handover.
- macOS arm64/x86_64 and Linux arm64/x86_64 release archives containing both
  `clank` and `clank-web-cloudflare`, licences and dependency notices. The website
  installer verifies SHA256 checksums and installs both executables.

### Changed

- Long-lived local processes react to filesystem, process and connection events
  instead of periodic polling. GitHub sources retain their configured polling.
- Wake messages are shorter and state the action needed to discharge each item.
- `clank status --watch -j` can watch multiple repositories in one process.
- Repository and user configuration have explicit format handling, migration and
  errors for unreadable settings; running processes retire across build upgrades.
- `clank init` chains existing plain post-rewrite hooks, respects `core.hooksPath`,
  and leaves symlinked or hook-manager-owned hooks alone. `clank doctor` reports
  how the hook is wired.

### Fixed

- Timing-sensitive tests and process shutdown fixtures now synchronize on the
  events they need. Shared Rust/Git fixtures reduce subprocesses. The Rust test
  suite and release tooling no longer require Python; the optional screencast
  recorder still uses it.
- Pending blocks pause the repository's review cycle without withholding unrelated
  messages or events. Legacy questions, answers and receipts migrate together;
  damaged delivery evidence stays unresolved instead of replaying old decisions.

### Upgrading from development builds

- Use `clank block answer <name> -m "answer"`, without an agent argument.
  `block ask --author` is removed. Block names are repository-wide; legacy
  name collisions receive stable suffixes reported during migration.
- Old hidden CLI aliases and `clank init --force-hooks` are removed. Use
  `clank --help` and the generated command reference for current spellings.

### Platform and verification notes

- Linux binaries use static musl and require Linux 5.3 or newer. `clank open`
  requires zellij; agent harnesses are installed separately.
- macOS binaries are unsigned and not notarized. Use the installer or build with
  Cargo; browser downloads may be blocked by Gatekeeper.
- Clean-account, installed-harness acceptance walks are not yet recorded as
  passed. The README's harness table distinguishes source version requirements
  from tested versions; automated fixture tests do not establish those claims.
- Clank is licensed under 0BSD. `clank licenses` prints bundled licence notices.

[Unreleased]: https://github.com/LLFourn/clank/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/LLFourn/clank/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/LLFourn/clank/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/LLFourn/clank/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/LLFourn/clank/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/LLFourn/clank/releases/tag/v0.2.0
