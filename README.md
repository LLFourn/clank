# clank

Multi-agent peer review around plans. One agent (the **master**) writes
a plan; reviewers weigh in; the master implements the complete plan in one
commit by default; reviewers sign off; the plan finalizes into a sealed record.

**New here? Read [the clank book](book/index.html)**: the ideas, the three ways to
use clank, and real recordings. Read it at https://llfourn.github.io/clank/, or
open `book/index.html` in a browser; it works offline. This README is the
reference.

Everything durable lives in `.clank/` and `git`. No server, no
database — the review history IS the commit history. One background process
per repo, the monitor, starts on its own when an agent waits or a TUI opens;
it watches the repo for every agent and holds nothing you would lose.

```
        master                                    reviewers
          │                                           │
  write   │  .clank/drafts/my-feature.md              │
  queue   │  clank queue add my-feature               │
 promote  │  clank queue promote my-feature ─────────▶│  woken with the intro
          │                                           │
          │◀──────────── CONTINUE / REQUEST_CHANGES ──┤  clank feedback write
          │                                           │
 implement│  git commit -m "[my-feature] …" ─────────▶│  woken with the commit
          │                                           │
          │◀──────────── CONTINUE / REQUEST_CHANGES ──┤  review corrections
          │                                           │
          │◀──────────────────────────── FINISHED ────┤  gate reviewer
  finish  │  clank finish my-feature                  │
          ▼                                           │
   .clank/finished/my-feature.md
```

Agents are woken when it is their turn — they do not poll, and you do
not chase them.

## The model

- A **plan** is a markdown file under `.clank/plans/`. Committing it
  (tagged `[<plan>] intro`) opens the review cycle. Each repo accepts at most
  one active plan. Finish or stash it before promoting, restoring or importing
  another run. An overlapping introduction made directly in Git is ignored
  with a visible warning; it does not displace the accepted plan.
- The **master** authors and implements plans. **Reviewers** review —
  at one of four tiers:
  - **commit** — reviews every reviewable commit as it lands.
  - **plan** — reviews at the plan stage (the intro / plan revisions).
  - **final** — reviews when the work is believed complete.
  - **gate** — folds into BOTH the plan- and final-stage reviews.

  A **standby** agent reviews nothing; it is woken only for events and
  messages.
- Implement a plan in one complete commit unless it specifies internal named
  milestones with a strong justification for their review boundaries. Do not add
  milestones merely to excuse incremental implementation. Reviewers must request
  changes for unjustified milestone plans or partial implementation without such
  milestones. Promotion, finalization and requested review corrections remain
  separate steps; every commit is still followed by stopping for review.
- Verdicts are `CONTINUE` (good, keep going — with a note on what's
  left), `REQUEST_CHANGES` (fix before proceeding), and `FINISHED`
  (the plan is done). When the gate says FINISHED, the master runs
  `clank finish`, which seals the plan (and, with `finish.autosquash`,
  collapses its commits into one).
- Roles are a property of the repo's **roster** (`.clank/config.json`,
  local-only), not per-session flags. A session clank launches is
  bound to its roster label at session start (and rebound after
  `/clear`); a session you start by hand binds with `clank as <label>`.

## Install

On macOS or Linux, the installer fetches a release's prebuilt binaries:

```sh
curl -fsSL https://llfourn.github.io/clank/install.sh | sh
```

It verifies the archive against the release's `SHA256SUMS` before it
installs anything, and puts `clank` and `clank-web-cloudflare` in
`~/.local/bin` (`CLANK_INSTALL_DIR` overrides it), saying so if that
directory is not on your `$PATH`. `CLANK_VERSION=0.6.0` pins a release;
otherwise it installs the latest. Release binaries exist for:

- macOS on Apple silicon (`aarch64-apple-darwin`) and Intel
  (`x86_64-apple-darwin`);
- Linux on x86_64 and arm64 (`x86_64-unknown-linux-musl`,
  `aarch64-unknown-linux-musl`). These are static musl builds, so there
  is no glibc version floor. Clank watches its subprocesses through
  `pidfd_open`, which needs Linux 5.3 or later. Releases are built and
  smoke-tested on Ubuntu 24.04.

Install with the script or with cargo. The macOS binaries are not signed
or notarized: a file `curl` fetches is not quarantined, but one a
browser downloads from the releases page is, and Gatekeeper blocks it.

Or build from source:

```sh
git clone https://github.com/LLFourn/clank
cd clank
cargo install --path crates/cli --locked
```

Either way you get `clank` and its `clank-web-cloudflare` host process.
The TUI starts that sibling executable when you turn on the
remote. Keep `--locked`: without it
`cargo install` ignores the committed `Cargo.lock` and re-resolves
every dependency to the newest semver-compatible version. The checkout
pins its Rust toolchain in `rust-toolchain.toml`, which rustup picks up.
`clank --version` prints `<version>+<sha>` for a checkout build (`.dirty`
when the tree had changes), and the TUI names its pane `clank <version>`.

clank is developed on macOS. A Linux CI job (`.github/workflows/ci.yml`)
runs fmt, clippy and every test on each push, so Linux builds and passes
the tests. A release tag (`.github/workflows/release.yml`) builds each
release target on a runner of that OS and arch and checks that the
binary runs and matches the tag; the test suite runs on Linux only. It
needs `git`, and
[zellij](https://zellij.dev) for `clank open`.

The floors below are what the source checks for. The test suite runs
against fixtures, not the installed agent tools, so a version counts as
tested only once a clean first run on it passed, along with that
harness's native acceptance tests ([the first-run
walk](docs/first-run-walk.md)). The evidence is
[`docs/harness-support.toml`](docs/harness-support.toml), and a test
holds this table to it.

| harness | floor in source | tested |
|---|---|---|
| Claude Code | 2.1.223 or later for the async loop; older versions get the legacy loop | not yet tested |
| Codex | no version check | not yet tested |
| Grok | 1.x, at least 1.0.46, advertising the native Stop decision gate | not yet tested |
| OpenCode | 2.x | not yet tested |
| agy (Antigravity CLI) | no version check | not yet tested |

The legacy loop is described in [How agents stay awake](#how-agents-stay-awake).
OpenCode and agy have no native acceptance test yet, so no version of either
can count as tested. clank also needs zellij's `zellij action override-layout`,
which 0.45 lacks; `clank doctor` checks for it.

Then wire it into your agents (Claude Code, Codex CLI, Grok CLI,
opencode, Google's Antigravity CLI `agy` — any or all):

```sh
clank setup
clank doctor      # verify
```

`setup` installs the role-split skills (`clank-master`,
`clank-reviewer`, `clank-standby`, plus `clank-github`) into `~/.claude/`,
`~/.codex/`, `~/.grok/`, `~/.config/opencode/` and `~/.gemini/config/` (or `$CLAUDE_CONFIG_DIR`,
`$CODEX_HOME`, `$GROK_HOME`, `$OPENCODE_CONFIG_DIR` when set), a `/clank`
slash command for claude, the clank opencode plugin
(`~/.config/opencode/plugin/clank.js` — session binding + work loop),
and merges its hooks into claude's `settings.json` (Stop, SessionStart,
PostCompact, SubagentStop and SubagentStart for the async loop, and the
`AskUserQuestion` question hook)
and codex's `hooks.json` (Stop, SessionStart), replacing clank's own
entries and keeping yours. Codex also gets a `clank` allow rule in
`rules/default.rules`. Setup sets `finish.autosquash` to true in
`~/.clank/config.json` unless you have set it. Grok gets a native adapter at
`$GROK_HOME/hooks/clank.json` (default `~/.grok/hooks/clank.json`): SessionStart
binds the session, Stop requests one ordinary background wait, and SessionEnd
releases that session's binding. Setup removes the retired Clank-owned tool hooks
while preserving unrelated user hooks.
agy gets a hook named `clank` in its user-wide `~/.gemini/config/hooks.json`
(SessionStart binds the conversation, Stop hands off like Grok's);
setup replaces only that named hook and keeps every other one. agy also gets
`command(clank)` in `permissions.allow` of `~/.gemini/antigravity-cli/settings.json`,
so it runs clank's commands without asking; setup refuses if a `deny` or
`ask` rule there names clank. agy reads the rule when it starts.
For a custom Grok launch profile, use
`clank setup --grok-agent <label> --repo <repo>` to install its hooks and
skills in that profile's home. Setup probes the selected executable once;
automatic launches require the complete adapter and Grok 1.x at least 1.0.46
advertising the native Stop decision gate. `clank auto off` retains manual operation.
These configuration/capability checks do not prove enabled completion
notifications or a model wake; doctor reports that distinction explicitly.

Managed agent launches inspect and repair missing or older setup-owned integration
for the provider they actually launch. This includes profile-specific HOME and
configuration directories, and an existing global OpenCode plugin loaded alongside
a custom profile. A locally edited integration file stops the launch with an
error naming it, and nothing is repaired; restore it or run `clank setup --force`.
Preview commands remain read-only. Repair runs at launch, with no idle polling or
setup daemon.

Claude launches also record workspace trust in the selected profile's user
configuration before execution: `projects["<main checkout>"].hasTrustDialogAccepted`
in `~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json` for a custom profile.
This follows [Claude's documented workspace trust model](https://code.claude.com/docs/en/permissions#project-allow-rules-and-workspace-trust);
linked worktrees share the main checkout's trust. Fresh starts, resumes and forks
use the selected repository as their actual working directory. Configuration is
merged under Claude's native write lock, preserving other settings and tool
permissions. A failed trust write stops launch with a retryable error; previews
do not record trust or consume fork intent.

`clank doctor` follows the configured launch profiles and reports their actual
asset paths. It probes the selected Claude executable for hook mode and the
selected Grok executable for native capabilities. Diagnosis does not install
anything; tools without a configured profile retain default user-scope checks.

Re-run `clank setup` after upgrading the binary: a new version can add
hooks (Claude's PostCompact, for one), and only sessions clank launches
repair them on their own. `clank doctor` warns about a missing one.
`--force` refreshes skill files you have locally edited.

### Upgrading

- **Running agents see nothing.** An install needs no restart of anything
  an agent is running. Each long-lived clank process watches the directory
  the binary is installed in (and the one a link to it points into), so
  it learns of an install the moment the file is replaced; none of them
  checks on a timer. Then:
  - a monitor finishes what it has already handed to a hook, retires, and
    its successor runs the new build;
  - a parked Stop hook, the wait under it, and a Grok or hand-armed
    `clank wait` each replace themselves with the installed build, in
    place: the same process, the same pipes, so the agent's harness sees
    one hook or one wait throughout, and no turn is spent on the upgrade.
    One that is in the middle of delivering work finishes that first, and
    a wait started while the old monitor is still on its way out waits
    for it, well past the minute after which an outage is reported. A
    wait given its own `--event` sources, `--for` or `--peek` runs those
    itself and is left as it is.

  From the moment a process sees the newer build it writes no shared state,
  so nothing an old build writes lands on top of a new one's files. If the
  new binary cannot be started (it is missing mid-install, say), the old
  process keeps waiting as it was and tries again, a little later each
  time.
- **`clank tui` and `clank status --watch` restart themselves** the same
  way. A TUI that is hosting a remote session or a tunnel, or has a text
  input open, does not: restarting it would drop your connection. It shows
  "newer clank installed · restart to upgrade" in its bar instead, and
  changes nothing until you restart it: a key or a remote action that
  would write, type into an agent's pane, stop it or open one is refused,
  and says so under the same words. The remote's own
  login sessions are the one thing it keeps up to date, since they are
  what keeps you connected. A status watch that could
  not restart says the same on stderr.
- **A file from another build is said to be one.** An agent state or a
  monitor's source account that this build cannot read is reported as
  written by another clank build, never shown as an agent with no state or
  a monitor that is not running.
- **`clank monitor upgrade`** moves monitors from before all of this onto
  the installed build.
- **A config written by a newer clank is refused.** `~/.clank/config.json`,
  `.clank/config.json` and each `.clank/agents/<label>/config.json` carry a
  `version`. A file without one is read as version 1, and the next write
  adds it. A version newer than this build reads stops the command with
  "written by a newer clank (version N; this build reads up to M)"; a file
  that does not parse stops it naming the file. Neither is skipped, and
  neither is written over.
- **`clank doctor` checks each config document**, reporting it as ok,
  missing, malformed or too new.

## Quickstart

Two agents reviewing each other, from nothing. Every block says whose
shell it belongs to — that distinction is the whole mental model.

**1. You — set up the repo and the roster.**

```sh
cd ~/src/my-project
clank init                                   # scaffold .clank/
clank agent add alice --tool claude          # the first agent is the master
clank agent add bob --tool codex             # later ones review commits
```

(Or seed a whole roster from a saved template: `clank init --team
<name>`; save one with `clank team save <name>`. A template saved as
`default` seeds every bare `clank init` of a repo with no roster.
Skipping `clank init` is fine: the first `clank agent add` in a repo
writes the same `.clank/.gitignore` and `post-rewrite` hook, but adds
only the agent you named — it never imports a team.)

`clank agent clone alice alice-2` adds a copy of an agent that starts
in a fork of its session: the same tool, launch profile and auto-mode
setting, `standby` unless `--review` says otherwise, and told it is
`alice-2`, not `alice` (nor the master). `--fresh` starts the copy in a
new session instead. The agent's page in `clank tui` has the same
action (`l`), where the new name is typed in.

**2. You — launch the team.**

```sh
clank open
```

This is the step that makes the agents exist. It needs
[zellij](https://zellij.dev): outside a session it starts one for the
repo; inside one it adds a tab. Either way the master sits on the
stage with the reviewers stacked beside it, and each pane is a real
agent CLI started in this repo. The arrangement is a layout composed
from the roster: when the roster changes — an agent added, removed or
promoted — the running `clank tui` applies the recomposed
layout to the live tab (zellij's `override-layout`, which 0.45 lacks), so alt+[ /
alt+] flip the CURRENT roster's arrangement, not the one from when
the session was opened. The layout also hands Alt+arrows to the
agents — codex edits its last message on Alt+Up — so in a clank
session focus moves on Alt+h/j/k/l, in every mode.

If the repo is already open in any zellij session on the machine,
`clank open` says where instead (the session, the tab, and how to get
there from where you are) and opens nothing. A tab or session that only
shares the repo's name is not it: the repo opens beside it, under a name
of its own. A session is found by what runs in it, never by its name, so
renaming a session changes nothing clank does with it.

(`clank agent start <label>` launches ONE agent — resuming its session
if it has one, or starting a fresh one if it doesn't. `clank open` is
what brings up the whole team.)

**A start takes, or says why not.** Before launching, `clank agent
start` (and so every pane, `clank open` and `clank spawn`) repairs what
the agent needs and can be fixed, one line per repair, and does nothing
when all is well: a directory in no git repository gets one (never one
nested in another repository, nor over git metadata it cannot read),
clank's hooks are installed in the store the tool will actually use,
and the tool's workspace trust is recorded there, leaving a decision
already made alone. A repair that fails refuses the start, naming what
failed, before anything launches; a preview (`--print`) writes nothing.
The tool is handed HOME and its store absolute, and a default store is
the store variable removed, never set empty: Claude Code 2.1.353 read an
empty `CLAUDE_CONFIG_DIR` as its working directory, kept its whole
config in the repo, and never ran clank's hooks.

A Claude start then awaits its own session's check-in, for 60 seconds.
The start's id goes to the session's hooks in its environment, so only
that session checking in ends it: not a binding that stood before, a
transcript written earlier, or a late hook of a start it replaced.
A launch whose exec fails records its error on that start at once; any
other start, once past the window, has `clank status` say `did not
start:` and why, from what that start left behind. Evidence counts as
the start's only when something ties it to the start: the session it
resumes, by its id, in any store, or Claude's own record of the process
the start became (`<store>/sessions/<pid>.json`, naming its session, cwd
and start time), trusted only when the process it records began in the
same second as the start's own, so a later process reusing the pid is a
candidate, never the start's. So it can name its session kept in another store
(Claude's default under HOME, or the working directory) than the one
clank set up, its session in the right store that never checked in (and
whether that store has clank's hook), a process that exited leaving
nothing, or a pane `clank spawn` opened that never launched it. A
session of the same repo that merely changed meanwhile could be another
Claude's, so it is named as a candidate and the cause is said to be
unknown. An agent attending the repo (`clank attend --child`, `clank
spawn --until reply`) is told once, when a failed launch is recorded or
at the deadline, and its attendance stands: a failed start is not a
reply.
`clank doctor` and `clank setup` ask the installed `claude` where it
keeps its config with the variable removed and with it set (`claude
agents --json` in scratch directories: no model turn, no login), and say
whether that is verified, a mismatch, inconclusive or could not be
probed.

**A pane is named by its agent, and that name is its identity.** Each
agent pane is titled with its label and its repo's tab name, `codex ·
clankstack`, so a session holding several repos still tells their agents
apart in zellij's pane lists; the TUI puts the agent's status glyph in
front (`👀 codex · clankstack`) and changes only the glyph as its state
or role changes. Clank finds an agent's pane by that name within the
repo's tab, not by the command it runs, so a pane you start by hand,
named for the agent, is that agent's pane: the label alone, or with the
repo's name after ` · `, but not another repo's. Rename one by hand and
clank believes you; the TUI then puts the glyph and the repo back.

Everything clank types into an agent (`clank nudge`, an interrupting
event, recovery's nudges and retries, user
commands) goes to the one live pane with that name in the repo's
workspace, as the tool the roster gives the agent. No such pane, two of
them, or a pane whose name could be read as two agents means nothing is
typed; once recovery's nudge has met that, `clank status` says which. Whether the tool may be typed into
unattended is decided by the tool alone: Claude, Codex and agy are, Grok
never is, and OpenCode is resumed through its plugin. `clank nudge` types
into all five.

The TUI learns that an agent's pane exited at its next listing of the
panes: when you open the agents panel or an agent's page, when an
agent's status glyph changes, or when the roster changes. A quiet TUI
can show a pane that has gone until one of those happens.

The name only means something inside the repo's **workspace**: the tab
that holds the repo's TUI pane (`clank tui --repo <path>`), in whatever
session that tab is. Two repos in one session can both have a `codex`;
each sees only its own. A repo with agent panes but no TUI pane open has
no workspace, so nothing finds, nudges or reconciles its agents until
its TUI is open again. Looking across sessions, a workspace counts only
when every session answered and exactly one TUI pane was found.

Clank remembers which labels it owns panes for (the runtime record
`pane-owners.json`, kept across TUI restarts): the panes it opened, the
roster's panes it saw, and the pane `clank as` renamed. So an agent
removed from the roster still has its pane recognised and closed. A
pane whose name matches nothing clank owns, such as a shell or an
editor, is never closed; when the record is missing the TUI lists such
panes as `not on roster, not closed` and leaves them for you. A pane
whose name could be read as two agents (`bob` and `💤 bob` both on the
roster) is refused rather than guessed.

**3. Each agent is bound as it starts.**

The pane's tool runs with `CLANK_AGENT=<label>` in its environment,
and clank's SessionStart hook binds that label to the session the tool
just created — so work can be routed to it — and rebinds it when
`/clear` hands the process a new session id. OpenCode has no such
hook, so clank has OpenCode create the agent's session first (`opencode api
session.create`, under the profile's executable, `launch.env` and
`--standalone`/`--server`), binds the id OpenCode returns, and launches it
with `--session <id>`: OpenCode 2.1.4 stores nothing for a `--session` id it
lacks until a prompt is submitted. Through a shared server (the background
service, or `--server`), whose plugin may have seen the session created
before it was bound, clank then marks the session bound in its metadata,
which is what has that plugin start the agent's wait; the rest of the
session's metadata is kept. The plugin clears the mark once a wait it
started on it has answered, so a mark still standing means no wait served
it: the next OpenCode loaded in the repo arms on it, and the next `clank
agent start` writes it again. A binding the server could not be told of is
undone. A start whose bound session OpenCode's
store does not have binds a new one the same way and says so; a store it
cannot read is resumed as bound. A forked OpenCode agent's
child session is prepared before it launches: `opencode api session.fork`
copies the source, `session.move` places the child in the fork, and
`session.get` must confirm it is stored there before clank binds it and
launches `opencode --session <child>`. Preparation uses the profile's
executable, `launch.env` and `--standalone`/`--server` in the fork, so every
call reaches the server the pane will open; `session.get`'s answer, not a
read of the store, confirms the child, so a `--server` fork prepares too. A
forked OpenCode agent with no source session starts fresh
and is asked to bind itself. agy's SessionStart runs at a new conversation's
first prompt, so clank launches it with one (`-i`), trusts the workspace for
that session only (`--settings '{"trustedWorkspaces":[…]}'`), and resumes it
with `--conversation <id>`. A forked agy agent's child is likewise made
before it launches: clank starts the profile's agy as `agy acp` in the fork
and asks it for `session/fork` of the source conversation into the fork, then
binds the child and resumes it with `--conversation`, since a resumed agy runs
no SessionStart to bind itself. Nothing to type.
Only a session you started yourself needs `clank as <label>`. Inside the
repo's workspace, `clank as` also renames its own pane to the label and
the repo, so clank can find it. It refuses, before binding anything, when another
live pane there already has that name; when the workspace cannot be
determined it binds and says the pane was not renamed; a rename zellij
refuses still binds and exits non-zero. The pane is renamed before the
session is bound, since the new binding is what has the TUI put the
glyph back on it. A renamed pane is that agent's pane like any other.
To bind a session for another agent, such as a child team's, use `clank
agent bind` instead: it reads nothing from your environment and touches
no pane.

From then on the session's binding is its identity, for every hook and
every clank command it runs. `CLANK_AGENT` only binds a session that
has no binding yet, and only from the hook of the process clank
launched. A Codex hook under the shared app-server daemon can't count:
it carries whatever the daemon inherited from another pane. Outside
any agent session, `CLANK_AGENT=<label> clank …` names you directly.

**4. The master — write and promote a plan.**

```sh
$EDITOR .clank/drafts/my-feature.md   # the plan body
clank queue add my-feature            # consumes the draft into the queue
clank queue promote my-feature        # activates it: commits the intro
```

**5. Reviewers — woken automatically, they write verdicts.**

```sh
clank feedback write --commit <sha> --verdict continue \
    -m "plan is well-scoped; implementation pending"
```

`-m` is required and git-shaped: summary line, then detail. The
verdict becomes the header — don't restate it in the message. It is
attributed to the agent the calling session is bound to.

**6. The master — implement, then finalize.**

Implement everything the plan specifies in one commit tagged `[my-feature]`,
then stop for review. Use separate implementation commits only for strongly
justified internal named milestones already specified in the plan. Address any
requested review correction and stop again. When the gate reviewer says FINISHED:

```sh
clank finish my-feature -m "<what changed>" -m "<why>"
```

The plan moves to `.clank/finished/`, and with `finish.autosquash` its
commits collapse into one.

## Watching it happen

```sh
clank status            # one-shot repo state
clank tui               # full-screen: the way you actually drive it
```

The TUI is the primary interface once a team is running: agent rows
with live state (`▶`/`⏸` auto on/off; `?` no pane open; `!` no pane, but
its process still runs),
per-agent pages (auto-mode, review tier, swap, reopen a closed pane,
remove), the plan and its verdicts, queued plans, and github event
pages. Under the queue, one `drafts: N` row lists `.clank/drafts/`; a draft's
page reads it and queues it (`e`) or queues and promotes it (`p`), with the
same checks as `clank queue add` and `clank queue promote`. Unqueue on a queued
plan's page sends it back there. The remote page shows the same count.
Above the log, a SOURCES region lists each agent's configured command, timer
and GitHub event sources, with the icon their events carry and what the monitor
says each is doing: running with its pid, backing off after an exit, following
another host's log, or not hosted. Without a running monitor it says so rather
than show a stale pid. Enter opens a source's page:
- its configuration, read-only;
- its events alone, newest first, each opening its event page;
- for a command source, `r` to restart its producer behind a confirm.

A restart is a request to the monitor. It stops only that source's whole
process group and starts it again, and is refused if the configuration it runs
has changed since the page showed it. When an edited source configuration was
rejected, the page says the monitor still runs the earlier one.
The TUI shows a `monitor` row only when something is wrong: an older build
still running (`restart to update`), stopped, not running, or unknown.
`clank status` always prints its `monitor:` line.

`clank status --watch` gives a live non-fullscreen view; `-j` emits JSON.
It and the TUI do work only when something happens: a file Git sees
changes (including tracked files under `.clank/` and force-added ones in
ignored directories), `.clank/` state changes, the monitor's fold moves,
a shown process exits, clank is installed, you type, or a clock on screen
is due to read differently. An idle repo costs them nothing, and the
working tree is walked once per change, not once per look. A watcher that
fails ends `status --watch` with an error; the TUI says so on screen.

### Watching many repos

A dashboard of several repos needs one process, not one per repo:

```sh
clank status --watch -j --repo ~/src/a --repo ~/src/b
clank status --watch -j --repos-from repos.txt   # one path per line
clank status --watch -j --repos-from -           # paths on stdin
```

Each line is one repo's status JSON with a `repo` field, the repo's
absolute path with symlinks resolved, written only when that repo's status
changes; lines of different repos never interleave. The first line of
each repo is its full status.

```text
{"repo":"/Users/me/src/a","repo_basename":"a","branch":"main", …}
{"repo":"/Users/me/src/gone","error":"open `/Users/me/src/gone`: …"}
```

With `--repos-from -`, stdin stays open and changes the set as the watch
runs: `+PATH` adds a repo, `-PATH` removes one, and a bare `PATH` adds it.
At the end of stdin the set stays as it is. A removed repo gets no more
lines. A line that names no repo (`+` alone, or bytes that are not UTF-8)
gets an `error` line naming it, and the watch goes on.

A repo that cannot be watched (it does not exist, is not a Git repo, or
its watcher failed) gets one `error` line and the others carry on. It is
tried again when its path changes, which is how one not made yet starts
once it appears, or when it is added again. A failure that is not one
repo's, such as stdin becoming unreadable, ends the watch with an error.

Work is per repo: an event in one repo looks only at that repo, and idle
repos cost nothing. One worktree stream serves every repo, and the Git
config files repos share (global, XDG, a shared excludes file) are
watched once. Adding or removing repos restarts that stream once per
change, and every repo is looked at again for what the restart may have
missed. Each repo adds about 14 file descriptors and two idle threads with
no monitor running, and about 3 descriptors when its monitor runs. The
watch raises its open-file limit as far as the system allows.

When clank is installed, the watch restarts itself as the new build with
the set as it stands (including repos added or removed on stdin, and a
line half written), goes on reading stdin, and writes every repo's line
once more.

Status JSON carries `active_plan` and `last_finished` as objects or `null`;
`last_finished` is shown only when no plan is active. A finished run carries
`duration_secs`, from its accepted intro to finalize by Git author time (clock
reversals clamp to zero; a squashed run's one commit is both ends). HEAD tag
corrections carry `unknown` and `extra_named` as a string or `null`, and
`untagged_touched` as an array of files the diff touched.

Status shows a commit warning only when it belongs to HEAD and amending that
commit can repair it, such as introducing another plan while one is active or
introducing several plans in one commit. Historical ignored introductions remain
part of replay's provenance, but do not clutter CLI or TUI status.

`clank log` marks each commit row in its gutter: `~` ad-hoc, `✎` planning,
`⚒` implementation, `⚑` finish, and `⁂` for one commit that finishes several
plans at once (a squash, or restored records), shown once with its subject and
a count: `⁂ 44cc9b2 Restore the simulator plans (81 plans)`.
`clank log --diagnostics` shows reconstruction evidence instead of the
timeline, including the responsible commit and reason, even after later work
retires it; `--json` emits typed records, and the usual range, `-n` and
`--plan` filters apply (`-n 0` for the whole first-parent history).

Enter selects whatever the cursor is on; every screen shows its own
keys along the bottom. A refresh that fails keeps the last view and says
why at the top of the log; it is tried again when something it reads
changes, and `s` in the log tries it again at once. If the TUI cannot watch
its installation, it says so once, and `w` in the log watches it again. The `remote` row under the agent list is the
remote: Space there (or `r` from the log view) is the switch. From a
shell, `clank remote on|off` asks the repo's running `clank tui` to do
the same, and `clank remote status` shows its state and address; on
while on and off while off change nothing. `clank remote link` prints
the link the page's `p` shows, alone on stdout, for a remote that is
already on: for the default host a fresh one-time login link, so
whoever reads that output — an agent included — can log in. An
existing host has no such link; it prints that host's own browser URL,
whose login is its own. In the
default mode, the TUI starts a separate host process on the port the
repo remembers in `.clank/config.json`, attaches this repo to it,
and sends your browser in. Switching off, or closing the TUI, stops
that owned host. When this repo names an existing host instead, the
switch attaches to it and leaves it running when detached. The glyph
beside the zellij one at the bar's right end shows its state from
any page.

To attach to a separately operated host, see the
[custom host example](crates/web/examples/README.md) for the `web.attach`
configuration and the host-side browser and connector credentials. The
[embedding guide](crates/web/README.md) describes the public service,
protocol, authentication, and route contracts.

The default host's page is behind a door, and the key is one token. Enter on the
row opens the remote page, which prints it; paste it into the page
and you are in. It is minted on first use and kept at user level — in
`~/.clank/remote-token`, mode 0600 — so it is the same token
for every repo's remote on this machine and it survives restarts —
paste it once per device, not once per session. Backspace on the
token row rotates it, which ends every session it opened. A token an
older clank left in `~/.clank/config.json` under `remote.token` is
moved to the store on first use; if both hold different tokens the
remote refuses to start until one is removed. A macOS install from
before the file (0.2.0 to 0.4.0 kept the token in the keychain, which
is no longer read) gets a new token on its first start and every
browser is signed out: the remote says so, and `clank remote link`
signs one back in. See
[SECURITY.md](SECURITY.md) for what this protects against.

The links make the paste optional rather than necessary: `o` on the
row opens the browser through a one-time link, so this machine never
pastes, and `p` shows that link as a QR for a phone's camera. Each
is good for one use within five minutes. Sessions last thirty days,
hashed in `~/.clank/remote-sessions.json`, and the page lists them;
Backspace revokes one, and a revoked session's stream ends at once.

A phone reaches the default host through a tunnel. With neither a
tunnel nor an existing host configured, the row reads `not configured`
and the switch refuses. Configure the default tunnel once in
`~/.clank/config.json` under `remote.tunnel`:

- `{"provider": "quick"}` — no account, no domain, nothing to
  install. An ephemeral `*.trycloudflare.com` handed out at start,
  spoken natively. Start here.
- `{"provider": "command", "run": ["ssh", "-R",
  "80:localhost:{port}", "nokey@localhost.run"]}` — any binary that
  forwards this port, with `{port}` substituted. Without a `url` the
  hostname is read from what the child prints on either stream,
  which is how the ssh services announce theirs; add
  `"url_contains": "localhost.run"` when it prints a banner or help
  link first. With a `url` (`"https://clank.example.com"`, a named
  cloudflared tunnel) the hostname is yours and is claimed before
  the child runs.

To attach this repo to a host started elsewhere, put this in the
repo's gitignored `.clank/config.json` instead:

```json
"web": {
  "attach": {
    "endpoint": "wss://host.example/connector",
    "session": "team",
    "credential": "connector-secret-from-the-host",
    "browser_url": "https://host.example/team"
  }
}
```

The TUI connects outward using the same session protocol as the
locally started host. Switching it off detaches this repo and leaves
that host running. The host owns browser login and must give the TUI
the connector credential separately; the TUI's token and session
controls are omitted for this mode. Plain `ws` and `http` are accepted
only for loopback hosts.

ngrok has no provider of its own — it wanted an account before
anything worked, and a reserved domain on top of that — but its agent
is a binary that forwards a port like any other:

```json
"tunnel": { "provider": "command",
            "run": ["ngrok", "http", "--url", "https://you.ngrok.app", "{port}"],
            "url": "https://you.ngrok.app" }
```

The `url` is not decoration. The agent writes its endpoint to its own
terminal UI rather than to stdout, so without it clank would wait for
a line that never comes; naming the domain on both sides claims the
endpoint instead of reading one.

A hostname you own is leased before its connector starts, because a
second connector against it would be routed to by the edge before
any teardown could undo it; one handed out at start is leased the
moment it is known. Either way one TUI holds it at a time and a
second is told whose it is. The URL reaches the row only once the
TUI has reached its own remote through it, and switching the remote
off ends the tunnel with it.

## Command reference

Run `clank <cmd> --help` for details; the skills carry the depth.

| Command | What it does |
|---|---|
| `init` | Scaffold `.clank/` (+ `--team <name>` to seed a roster) |
| `setup` | Install skills, hooks + the opencode plugin into `~/.claude`, `~/.codex`, `~/.grok`, `~/.config/opencode`, `~/.gemini/config` |
| `doctor` | Diagnose repo / user / session setup; exits 1 on FAIL |
| `as` | Bind this agent session to a roster label |
| `auto` | Per-agent auto-mode: `on` / `off` / `status` |
| `tui` | The full-screen pane: the way you drive a running team (Enter on a github row opens the event page: preview, ack, open-in-browser; Enter on a block's question opens the block page to answer it; Enter on an agent's row always opens that agent) |
| `status` | Repo state; `--watch` re-prints it as it changes, `-j` JSON |
| `wait` | Block for work; `--peek`, `--for`, `--event` (see Extra wake sources) |
| `run` | Run a long command under clank, so clank knows it is in hand (see below) |
| `attend` | Tell clank which subagent you are waiting on, by name; several can be attended at once (see below) |
| `loop` | `set` / `show` / `end` an agent's loop: a standing instruction it is woken with when its role owes nothing (see below) |
| `events` | Event inbox: `list` / `show` (metadata only) / `read` (content, recording delivery) / `ack` / `reply`; standing wake sources: `watch list` / `watch add` / `watch remove` / `watch transfer` (see below) |
| `send` | Put a message in an agent's inbox (`--to <label>` or `--master`, `--repo` for another repo; `--interrupt` also tries to interrupt) |
| `nudge` | Interrupt an agent and type a message into its terminal, for when `send` cannot be delivered |
| `user-command` | Type a person's command into the asking agent's terminal as `!<command>`: `submit` / `status` (see below) |
| `feedback` | `write` / `read` review feedback via a typed surface |
| `queue` | `add` / `promote` / `remove` / `unqueue` (back to drafts) / `reprioritise` queued plans |
| `finish` | Finalize a FINISHED plan (`-m` required; autosquash-aware) |
| `unfinish` | Move a finalized plan back to active |
| `rereview` | Make every reviewer review a plan's latest commit again |
| `agent` | Roster: `add` / `clone` / `make-master` / `remove` / `list` / `set-review` / `swap` / `config` / `start`; `bind <label> --session <id>` binds a named session to an agent (see *Closing and reattaching a team*) |
| `team` | Your saved teams (`save` / `list` / `show` / `remove`) and your agent library (`agent add` / `agent remove` / `agent list`), shared across repos |
| `fork` | `create` a linked worktree with the whole team's sessions forked into it (`--fresh` starts them new instead, orientation prompt intact; it seeds a fork being created, and reopening one never re-seeds); `list` / `remove`; `recover <agent> --child <id>` / `--forget` settles an OpenCode fork whose reply was lost |
| `spawn` | Start a clean-room team in a new repository: committed seeds, a master, its brief with your reply route, your attendance, then its tab (see *Spawning a clean-room team*) |
| `open` | The team workspace in zellij: a tab inside a session, a session of its own outside one |
| `close` | Stop a repo's TUI, agents and monitor; `--rm` then deletes it (see *Closing and reattaching a team*) |
| `remote` | This repo's remote, through the `clank tui` that owns it: `status` / `on` / `off` / `link` (prints a one-time login link; whoever reads it can log in) |
| `log` | Chronological commit + review timeline (`--oneline`, `-j`); `--diagnostics` inspects history reconstruction issues |
| `html` | Render the event log + status to a static site; `html open` |
| `diff` | Launch the configured editor on a plan / range diff |
| `stash` | Set a plan's commits aside (bare or `push`, like `git stash`) / `pop` restores / `show` / `drop` / `list` |
| `pick` | Copy plans (commits + files) from another branch (`--from`) |
| `purge` | Strip a plan's `.clank/` artifacts from history (`--drop` = all of it) |
| `block` | Questions only the human can answer: the master's `block ask` (`--permission` for a refused permission, see *Permission blocks*), the human's `block answer` (`--nudge` types the answer into the agent's terminal), `block list` to read what is still open or undelivered, and the agent's `block read` for an answer too long for its wake, which prints it whole and records it delivered. Delivering an answer deletes its block; the agent acknowledges nothing |
| `config` | Read/write typed config values (repo or `--global`): `review.adhoc_feedback`, `review.plan_feedback`, `review.require_commit_prefix`, `hooks.blocked`, `diff.editor.command`, `diff.wait`, `finish.autosquash`, `recovery.blind_nudge`, `recovery.stall_warn`, `recovery.stall_nudge` |
| `export` | Dump the repo's roster config as JSON |

Some commands are hidden from `clank --help` because clank runs them
itself or they exist for one-off upgrades. They still work:

- `stop-hook` and `question-hook` are the tool hooks `clank setup` installs.
- `rewire --from-stdin` is the `post-rewrite` git hook `clank init` installs;
  it remaps feedback after a rebase or amend. Init puts it where git looks,
  `core.hooksPath` included, and chains an existing plain hook behind it.
  A symlinked hook or one a hook manager owns (husky, lefthook, pre-commit)
  is left alone, and `clank doctor` prints what to add to it.
- `monitor start` runs the per-repo watcher that every wait and TUI shares.
  A parked wait starts one when none is running, and an open `clank tui`
  keeps one up: when its monitor retires or exits, the TUI starts the
  successor. While another client, a held lease, a newer monitor or a
  broken config stands in the way it tries again only when that could have
  changed, says once that no monitor could be attached, and `m` in the log
  tries again at once. `clank status --watch` only subscribes
  and never starts one. `monitor upgrade` replaces monitors from
  builds that predate self-retirement; run it once after upgrading from one.

### Messages: send, interrupt, nudge

Three levels, for three situations:

- `clank send` writes a durable event to the agent's inbox. It wakes the
  agent until the agent acknowledges it with `clank events ack`.
- `clank send --interrupt` writes the same durable event and also tries to
  interrupt the agent's current turn. If the interrupt cannot be made, the
  event still waits in the inbox.
- `clank nudge` is the recovery route for when the inbox cannot reach the
  agent at all: a wedged hook, a stale binding, a wake that never fires. It
  interrupts the agent's pane and types the message into its terminal,
  reading no inbox and finding the pane by its name alone. Into Claude,
  Codex and agy it types the way every automatic writer does: it types only
  into an empty input, presses Enter once, and calls the message delivered
  only when the agent's own transcript records it (the binding is read only
  to find that transcript). Grok and OpenCode, whose input cannot be read,
  get the interrupt key, the message and Enter unread. Nothing waits to be
  acknowledged, but each attempt and its outcome (`submitted`, refused, or
  indeterminate) is kept in the agent's nudge history.

Blocks belong to the repository. The master asks with
`clank block ask <name> -m "question"`; the human answers with
`clank block answer <name> -m "answer"`. Reviewers raise `REQUEST_CHANGES`
when progress needs to stop; the master decides whether to ask the human.
A block pauses the repo's review cycle, while messages and events still arrive.
The master raises no block while the repo is idle (no active plan, nothing queued).

Names are unique across the repository, and a name is reused only once its
block is delivered: asking it again while its question is pending, or answered
and undelivered, is refused. The original asker is attribution only. An answer
follows the current master and survives its removal or replacement until a
wake delivers it. Delivery is best effort and records nothing: once the wake
carrying the answer is emitted, the question and answer are deleted, and no
later session or master is shown it again. A wake that failed to emit deletes
nothing, and the next one carries the answer. Until delivery, `clank block
list` shows it. Without a master, questions and answers remain stored. Blocks from before
v0.2.0's repository layout, under `.clank/agents/<label>/blocks` and
`unblocks`, are not read or carried over: ask them again.

### Permission blocks

Some refusals are lifted only by your own message in the agent's terminal:
Claude Code's auto-mode classifier trusts what the user typed, and an
ordinary block answer reaches the agent as a hook's reminder, not as your
turn. A permission block is answered by typing your answer there for you.

- `clank block ask <name> --permission -m "<what was refused, and why it is
  needed>" [--suggest <text> | --suggest-file <path>]` raises one. The
  suggestion is the agent's guess at the message that would lift the
  refusal ("yes: push repro-ci-experiment to the fork"). It is stored and
  shown, and never sent unless a person sends it.
- `clank block answer <name> --nudge --override-permission-classifier
  -m "<text>"` types the text
  into the agent's pane as your message, through the same pane discovery,
  input path and nudge history as `clank nudge`. Once the text is
  submitted the agent has it, so the block is delivered and deleted. A
  plain `block answer` to a permission block, from the CLI or the browser,
  is refused with an error naming `--nudge`. `--nudge` works on an ordinary
  block too, and delivers it by typing. The TUI's answer on a permission
  block always nudges, its input starting as the suggestion.
- If you type the answer into the agent's terminal yourself, clank cannot
  see it. Run `clank block answer <name> --delivered
  --override-permission-classifier` once you have: nothing else completes
  the block.
- Answering a permission block from the CLI (`--nudge`, `--resend` or
  `--delivered`) also needs `--override-permission-classifier`; without it
  the command is refused, naming the flag and saying a person must run it.
  The name is aimed at the agent's own permission classifier, which refuses
  a command announcing it bypasses permission checks, so an agent cannot
  approve its own refusal or another agent's. It is a hint to that
  classifier, not enforcement: an agent running without the classifier can
  still pass it. A person in their own terminal, or the site, passes it
  deliberately; the TUI's keypress is a person's and needs no flag, and an
  ordinary block ignores it.
- A nudge whose outcome is unknown (its confirmation timed out after the
  text may have been typed, or its process was interrupted) leaves the
  block unresolved: `status`, the TUI and `status -j` show "nudge outcome
  unknown: <reason>" with the text and when it was typed. Nothing resends
  it, and every other answer is refused until you settle it:
  `clank block answer <name> --delivered` if you saw the text
  arrive (the block is deleted, nothing is typed), or `--nudge --resend -m
  "<text>"` if it did not, or a duplicate is acceptable (each with
  `--override-permission-classifier` on a permission block).
- Stored block state clank cannot read (a damaged header, an unknown kind, an
  attempt record that is malformed or cannot be read) is never taken for
  absent or plain. The block stays visible with the reason (`unreadable` in
  `status -j`), is neither answered, retried, delivered nor deleted, and
  waits for a person to repair the files.
- At most one nudge is typed per ask unless you pass `--resend`. A nudged
  answer is never delivered again as a wake: the agent saw it typed.
- In `status -j`, every block carries `kind` (`plain` or `permission`),
  `suggestion`, and `nudge`: `null`, or for an unsettled nudge
  `{"outcome": "unknown", "reason", "diagnostic", "attempt", "text",
  "started"}` (only `reason` and `diagnostic` for an unreadable record),
  and `unreadable`: `null`, or why part of the block cannot be read. `kind`
  is `unreadable` when the kind itself cannot be read.

### User commands

Agents reach actions their permission checks deny but you are happy to do
yourself: pushing a branch, opening a PR. The story site shows such a
command with a Run button. Pressing it does not run anything in the site:
clank types `!<command>` into the terminal of the agent that asked, Claude
Code's bash mode runs it as your own input, and the output lands in that
agent's conversation, which then answers it.

This is a convenience, not a security boundary. Every agent and the site
run as the same Unix user, and any of them can already type into any pane.
What clank guards against is a press that repeats or lands in the wrong
place.

**Interface.**

- `clank user-command submit` reads one JSON request from stdin, never
  argv: `{repo, agent, session, id, command}`. `repo` is the repo's
  canonical path, `agent` a roster label, `session` the session bound to
  that label now, which must be a Claude Code session, `id` 1 to 64 of
  `[A-Za-z0-9_-]`, and `command` one non-empty line of at most 4096
  characters with no control characters.
- `clank user-command status --repo <r> --agent <a> --id <id>`.

Both print `{id, state, reason, admitted_at, updated_at}`, never the
command. A refused `submit` prints `{"state": "refused", "reason": …}`,
exits 1, and files nothing.

**States.** `admitted` → `waiting-for-idle` (with a reason) → `dispatching`
→ `delivered` | `unconfirmed` | `refused` | `failed-not-started`. The last
four are terminal and are never rewritten. `delivered` means the terminal
accepted the `!` line and Enter, not that the command succeeded.
`unconfirmed` means something may have been typed; it is never retried. A
request not typed within ten minutes of its admission is refused as
`expired`: a press is for now, and a waiting request releases its agent's
parked turns. Every terminal outcome is added to the agent's nudge history.

**At most once.** The same id asking for the same session and command
returns the existing state (and has the monitor look again at a waiting
one); the same id with anything else is refused and changes nothing.
`dispatching` is synced to disk before the first byte is written, under the
request's lock; a reader that later finds it with the lock free records
`unconfirmed`. The ledger is `~/.clank/user-commands/`. A record there that
cannot be read is never treated as absent, and one an older clank filed is
refused, never typed, so its id never runs again.

**Where it is typed.** Only the repo's monitor dispatches, on its existing
wakes (turn-ends, record reads, the store's own files changing, a waiting
request's expiry), never by polling a pane. It types only when the agent's
latest turn completed, no question, block or presentation is pending, no
hook is held, the session binding still matches, the pane's launch is the
one first found, and one dump reads Claude's input as an empty prompt. An
agent parked in its Stop hook is released first (the turn ends instead of
parking) and looked at again a moment later. Each attempt holds the request
lock, then the pane's write lock, reads the input, and only then asks the
monitor whether the agent is still idle, takes the agent's state lock and
checks the clock, binding and launch again before it records `dispatching`
and types. The monitor's own pane writers give way to a reserved pane
rather than wait. A person typing between that dump and the write can mix
with the command; the outcome is then `delivered` or `unconfirmed`, never
retried.

**Tools.** Claude Code only. Codex and agy have a shell mode but no
verified rendering of a command run in it, and Grok and OpenCode have no
readable input line; all four are refused.

**Ordinary text cannot reach a shell mode.** Every other pane write
(`send --interrupt`, recovery, the web chat) goes through one
admission rule: CR becomes LF, Tab a space, other control characters
U+FFFD, and a leading `!` gets `·` before it. It then types only when one
dump reads the input as an ordinary prompt (Claude, Codex, agy). Grok's
and OpenCode's input cannot be read, so their panes are never typed into.
Otherwise it is refused and an event wake stays pending. Codex's
app-server and OpenCode's plugin take the same admitted text. `clank
nudge` admits the same way into Claude, Codex and agy, and types into Grok
and OpenCode unread.

**A prompt is typed into an empty input and sent once.** `clank nudge`, an
interrupting event and recovery's typed sends type into Claude or Codex one
way, under the pane's lock and within one deadline. The input must read as
empty; anything else, a draft of any kind included, is refused before any
key. An interrupt goes to Codex always and to Claude only while its turn
runs, since a key typed straight after an idle Claude's Esc is swallowed;
after it, the input must still read as empty, or nothing more is typed. The
message goes in after a space, so a key lost to a terminal race is that
space, and a second later the submit key is pressed once. It counts as
delivered only when the agent's own record gains it after the attempt
began: a Claude user turn or queued prompt, or a Codex user message, with
the whole text, its leading space kept or lost. Without that record it is
indeterminate, and never replayed.

**The evidence it rests on.** Delivery is gated on an observation made in
a throwaway pane against the installed Claude Code, committed as
`USER_COMMAND_EVIDENCE` in `crates/cli/src/cli/pane_input.rs`: that a typed
`!<line>` plus Enter runs as one bash command (quotes, `$`, a line at the
chosen `max_command`), what its bash mode looks like in a `zellij action
dump-screen --ansi` dump, and whether a bash-mode command fires a Stop hook.
Without it every request is refused at dispatch. Claude Code 2.1.308 ran
lines up to 3037 characters whole and dropped a chunk of longer ones, so a
command over 2000 characters is refused at dispatch.

### Background work: run and attend

Clank detects no background work, for any harness. An agent marks all of
it, and what it does not mark is not tracked: messages wait until its turn
ends. Marked work keeps work the agent has already been shown from waking
it again while the work runs; new work still wakes it.

- `clank run --desc "two words" -- <command>` is how shell work runs,
  started without blocking the agent's turn (each tool's skill names its
  form). Clank registers the run with the monitor, then becomes the
  command (same pid, stdio and exit status). When that process is gone,
  by exit, kill or a reused pid, the run is no longer attended. On
  Claude, Grok and agy clank sends nothing and leaves the run's end to the
  harness: Grok's source says it reports its background tasks' ends, agy
  1.5.30 was observed to wake its idle agent when a background command
  ended, and Claude's doing so has not been recorded (each claim's
  evidence is in `docs/harness-support.toml`). Codex 0.167.2 was observed
  never to continue an agent parked in its synchronous Stop hook when a
  background command exits, and nothing shows OpenCode doing so. On those
  two clank tells the agent's session, at its next Stop, that the run
  ended. The notice belongs to the session that
  started the run: a rebind drops it, and a notice whose wake fails to
  send is not sent again. Clank never knows the exit status: output and status
  are wherever the run was launched. Background work started without
  `clank run` never wakes a Codex or OpenCode agent. With no monitor to take the registration,
  the command is refused and does not run.
- `clank attend "<name>"` declares other work, such as a subagent. It
  takes effect at once. Where the harness's Stop lists its own background
  tasks (Claude's `background_tasks`, Grok's `backgroundTasks`), the name
  is matched to the one live task with that description; the listing
  never creates attendance, and a task nobody declared is ignored. A name
  that matches several tasks, or none within two Stops, is dropped with a
  notice saying what the harness lists. Where there is no listing (Codex,
  OpenCode, agy, whose `fullyIdle` names no task) the declaration stands
  until the agent clears it. A person's
  message never ends one, and clank never says the named work finished.

A declaration bound to any task but a subagent ends when the listing no
longer has that task. A declared subagent stays attended through work
it may have started. A subagent that backgrounds a long command and ends its turn to wait for
it leaves the harness's listing, and comes back under the same id when
the command exits, so its absence alone does not end the declaration.
Nothing in a listing says who started a task, so this is inferred:

- When the subagent stops (Claude's SubagentStop hook), every task in
  the listing that no earlier listing showed, other than subagents and
  the agent's own `clank wait`, may be its work. With any, the
  declaration is parked on them; with none it ends. Without that hook (Grok, or a hook that was lost) the same is
  read from the first Stop of the agent's that no longer lists the
  subagent.
- A parked declaration becomes live again when the subagent starts
  again (SubagentStart) or a listing shows it, and ends when a later
  listing has neither the subagent nor any task it was parked on. What
  it quieted is then handed to the agent's waiting hook at once.
- Reports are ordered by when each hook started, never by when they
  arrive. One that cannot be ordered never ends or parks anything. A
  start that cannot be ordered leaves the declaration standing: when it
  carries the same time as the report before it, a report from strictly
  later settles it; when its time is missing or earlier, which may be a
  clock that went back, no report can, and it stands until
  `clank attend --clear` or its `--expect` check-in.

What this does not promise: a task that existed before the subagent
never holds its declaration, but one the agent itself started while the
subagent was running cannot be told from the subagent's, and holds it
until that task ends or `--expect` passes. Status and `clank tui` say
which case it is: `waiting on shell "Run the tests"` when the agent was
stopped throughout and so cannot have started it, and the same with
`(may be yours)` when it could have. A subagent declared before the
session's first Stop has a long-running task of the session's own, such
as Claude's artifact monitor, held as its work too, because no earlier
listing showed that task.

An agent attends several things at once. Each `attend` or `run` adds one
entry, or renews what already stands under that name or process, and
never touches another. Each takes `--expect` (default 5m): if it still
stands past that, the work already shown wakes the agent again through
its wait, and it is checked in on once. The check-in is a notice its
parked hook returns, never text typed into its pane: if the agent is
parked it comes at once, and otherwise (mid-turn, or with no waiter) it
waits for the next park. A Grok or agy agent parks in its background
wait, which is handed the check-in, and the same work, by the same rule
as a parked hook: while it attends, only work it has not received wakes
it. Nothing reports such an agent's turn starting, so a check-in that
falls due after it armed its wait may reach it mid-turn; without a wait
it rides the next turn end. Every entry due before one delivery shares that
one check-in, which beside owed work rides the same wake. It is spent
only when that wake is delivered; a failed or lost one leaves it owed,
and the row says `check-in due` until then. Nothing is cancelled and
nothing times out. `clank attend "<name>" --expect 1h` renews an entry, a
run's by its `--desc`; `clank attend --clear "<name>"` withdraws one, and
`clank attend --clear` all of them. `clank tui` shows every entry on the
agent's row and its detail page, with the reason for any that covers
nothing now.

### Attending another repository

An agent orchestrating child teams, each a clank repository of its own,
attends each with `clank attend --child <dir> [--until commit|reply|finished]
--expect 2h`. `--repo` stays the repository whose agent attends; the
child is named by its own flag, and the entry by the child's path unless a
NAME is given. One wait of the parent's then covers every child, in place
of a background `clank wait --for commit --repo <dir>` per child and
timers polling `clank status --repo`.

- What ends it: `commit` (the default: the child's HEAD moves, the first
  progress of any kind, a finish included), `finished` (a plan finishes
  there), or `reply` (one of the child's agents messages this agent, as
  `clank send --reply-to` routes it). Only what happens after the
  declaration counts: it records the child's HEAD, its finished plans and
  the messages from the child already in the inbox, so an old commit, an
  old finish or an earlier message never ends a new one. A reply is a
  message from an agent sent from the child's worktree or one under it.
- The parent's monitor watches the child's refs, workflow files and
  agents' published state, the same files `clank wait --for` watches, and
  looks again only when they change. A commit or finish is told as a
  message in the parent's own inbox, owed until acked like any message,
  which ends the attendance; a reply is its own message. Nothing in the
  child is acknowledged, and only its fold cache is written, as
  `clank wait --for` writes it.
- While it stands, each stall the child shows is told once, as a message,
  and the attendance stands: an agent past its deadline whose check-in
  has not reached it, an agent owed work with nothing connected to take
  it, its monitor not running, or a block waiting for a person. The same
  stall is told again only after it cleared. A stall shows when something
  in the child changes, or at the declaration: a monitor that dies with
  nothing else changing is not noticed until then, and the parent's own
  `--expect` check-in is the bound.
- A child that is deleted, loses its `.clank` or its git repository, or
  whose watch stops, ends the attendance with a message saying why. Its
  `--expect` check-in works as for any entry.
- Renewing the same child under the same name opens a new expectation and
  takes the new `--until`, keeping the mark it was declared with, so a
  commit made since is still seen. A new `--until` is watched afresh: a
  look made for the old one ends and tells nothing. The check-in's
  `clank attend <name> --expect` renews only the expectation, keeping the
  watch and the description. The same name on two children is two
  attendances, each watched and ended on its own.
- What a look sees is written to the agent only while the monitor owns
  the repository and the attendance it was made for still stands in the
  same session. That is checked last while holding the lock every writer
  of the agent's messages takes, so a write queued behind another is
  judged when it can append: a clear or a renewal to another end revokes
  it before the command is answered, the loss of the repository revokes
  it, and a rebind is read from the binding then. Only an append already
  under way when it was revoked lands. It is recorded only once written,
  and checked again then, so no look can end what replaced the
  attendance it was made for. `clank attend --clear --child <dir>`
  clears it by its default name. A rebind of the parent's session ends
  every attendance it had, children included; a parent monitor that was
  down looks at each child when it starts, against the mark.

### Spawning a clean-room team

`clank spawn <dir> (--agent <name> | --tool <tool>) [--model M] [--effort E]
[--seed FILE]... --brief FILE` starts a team in a repository of its own, in
one command:

```sh
clank spawn ../team-codex --tool codex --effort high \
  --seed PROMPT.md --brief kickoff.md
```

- It creates `<dir>` (absent, or an empty directory outside every git
  repository), sets clank up there as `clank init` does, and commits
  `.clank/.gitignore` and the seeds, each at the root under its own name,
  so the team starts on a clean tree whose one commit is its baseline. The
  commit is made as the identity git would use there; where git has none,
  the spawn is refused before anything is written.
- It rosters one master: `--agent <name>` copies it from your library
  (`clank team agent add`), launch and initial prompt included, since they
  are how that agent is configured; `--tool` defines it here, with the
  tool's own arguments after `--`. `--model`/`--effort` pin it as on `clank
  agent add`; `--label` names it (the library name, or the tool's, by
  default).
- It queues the brief in the master's inbox. Run by an agent, the brief
  requires a reply to that agent in the invoking repository, as `clank send
  --reply-to` routes one; `--reply-to <agent> [--reply-repo <path>]` names
  another. A person running it gets no reply route unless they name one.
- It attends the team for the agent running it, as `clank attend --child
  <dir> --until reply --expect 1h` does (`--until` and `--expect` change
  them), marked once the brief is queued and before the team can run, so
  only what the team does counts. `--until reply` is refused when the
  replies go to someone else. A person, or an agent with no session, gets
  no attendance, and is told so.
- Last, inside zellij, it opens the team's tab, as `clank open --repo
  <dir>` does; `--no-open` leaves it shut. Outside zellij it prints that
  command instead.

Nothing else of yours carries over: not your session binding or
transcript (the master starts a session of its own), not your roster,
plans, queue or config. Everything that can be refused is checked before
`<dir>` is touched: a taken destination, a seed that is not a file, two
seeds with one name or one named `.git` or `.clank`, the master's settings,
git's identity, and your identity and reply route.

A spawn that stops part way says what it had made, and the same command
run again finishes it. Its record, `.clank/spawn.json`, holds a digest of
the request and the handle the brief is queued under, chosen before it is
queued: a rerun skips each step already done and never queues the brief
twice. A different request for the same directory is refused. The record is
also what lets `clank close --rm` delete a spawned team without `--yes`.

### Closing and reattaching a team

`clank close --repo <dir>` stops what clank runs for a repository, and
only what it can prove is that repository's, never anything found by
matching `ps` output:

- The TUI first, since it reopens an agent's missing pane. It is
  signalled (TERM, then KILL after 12s) only at the pid its status lease
  records, while that pid still has the birth recorded with it, runs as
  you and is a `clank tui`; it is gone once the lease is free.
- Then the panes zellij reports clank launched for the repository, in any
  session, and, in the repository's tab, the agent panes clank recorded
  owning. Every other tab and pane of a shared session is left alone; a
  pane there titled as an agent clank never recorded opening, or as two
  agents, is reported and left open, as is the pane running `clank
  close`. Closing a pane ends its agent. A Claude session Claude Code
  keeps in the background after its pane closes is reported, with the
  `claude attach` that reaches it: Claude names no pid for it. It is
  looked for with `claude agents --json` run as the agent's own launch
  runs, under its profile's executable and environment in the
  repository, so a profile `HOME` or `CLAUDE_CONFIG_DIR` is the store
  asked. A listing that fails, or a bound agent whose profile cannot be
  told (it left the roster, or no `HOME` is known), counts as still
  running.
- The monitor last, once no agent is left whose waits would start it
  again: at the pid the repository's monitor published, proven a `clank
  monitor start` of this repository by its birth.

Agents running outside zellij are not seen. A pane counts as gone only
when a listing every zellij session answered no longer has it; a session
that did not answer, or a tab whose TUI pane is open in several places,
proves nothing gone. Running it again once everything is stopped finds
nothing and succeeds. Whatever it cannot prove gone is reported and the
command fails. Agent sessions stay bound, so
`clank open` resumes the team.

`--rm` then deletes the repository, only once nothing of it is left
running. A fork `clank fork create` recorded making (its
`.clank/fork.json`, written for clones and, from this release, for
worktrees) is removed as `clank fork remove` removes it: a worktree through
git, which keeps its branch, refusing uncommitted work; a clone refusing
commits its source cannot reach. Being found as a fork is not that record: a
worktree made by hand on a branch, or one forked before the record existed,
needs `--yes`, like any other repository. A repository `clank spawn` made
(its `.clank/spawn.json`) is deleted without `--yes` only while its team
has added nothing there: its only refs are HEAD and the branch it was
seeded on, both still at the seed commit, no reflog entry names anything
else, and the tree is clean. A branch, tag, stash or reset-away commit of
the team's withholds that, since work there exists nowhere else; it is
checked again just before deleting. `--yes` also overrides those
refusals; a linked worktree is still removed through git. `--rm` refuses, before
anything is closed, a symlink, `/`, your home directory or one holding it,
a directory the command runs inside, anything that is not the root of a
clank repository, and a repository with linked worktrees.

To reattach a session later, perhaps into a recreated repository, bind it
by id: `clank agent bind <label> --session <id> --repo <dir>`. The tool
is the label's roster tool unless `--tool` names another, and the session
must be in that tool's store, under the launch profile's `HOME` when it
sets one, before the binding changes: a session the store lacks is
refused and the old binding kept. Your own session variables are never
read, so an orchestrator binds its child's session, not its own. OpenCode's
store cannot be read, so an OpenCode session needs `--force`.

## Layout

```
<repo>/.clank/
├── plans/                          # active plan — TRACKED
├── finished/                       # finalized plan records — TRACKED
├── queue/                          # queued plan bodies (NNN-<name>.md)
├── drafts/                         # staging area consumed by `queue add`
├── config.json                     # roster + repo config — local-only
├── stash/                          # stashed plans
├── agents/<label>/
│   ├── config.json                 # what you set: auto-mode, wait_events
│   ├── state.json                  # runtime state: binding, turn, questions, recovery
│   ├── events/                     # inbox WAL (see `clank events`)
│   ├── nudges.jsonl                # nudge history
│   └── feedback/<sha>.md           # this agent's review notes
├── cache/                          # local fold cache
└── .gitignore                      # allow-lists the tracked paths
```

Only `plans/`, `finished/`, and the managed `.clank/.gitignore` are
committed. Everything else is per-user state.

```
~/.claude/skills/{clank-master,clank-reviewer,clank-standby,clank-github}/
~/.codex/skills/{clank-master,clank-reviewer,clank-standby,clank-github}/
~/.grok/skills/{clank-master,clank-reviewer,clank-standby,clank-github}/
~/.config/opencode/skills/{clank-master,clank-reviewer,clank-standby,clank-github}/
~/.config/opencode/plugin/clank.js  # opencode binding + work-loop plugin
~/.gemini/config/skills/{clank-master,clank-reviewer,clank-standby,clank-github}/
~/.claude/settings.json             # claude Stop, SessionStart, PostCompact, Subagent{Stop,Start} + question hooks
~/.codex/hooks.json                 # codex Stop + SessionStart hooks merged in
~/.codex/rules/default.rules        # codex allow rule for `clank`
~/.grok/hooks/clank.json            # grok SessionStart, Stop, SessionEnd adapter
~/.gemini/config/hooks.json         # agy's `clank` named hook: SessionStart + Stop
~/.gemini/antigravity-cli/settings.json  # agy allow rule `command(clank)`
~/.clank/config.json                # agent library, teams, hooks, defaults
~/.clank/setup-manifest.json        # what setup wrote, so it can tell your edits from its own
```

Each tool root honours its override: `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
`GROK_HOME`, `OPENCODE_CONFIG_DIR` (else `$XDG_CONFIG_HOME/opencode`). agy
documents none, so its root is always `~/.gemini/config`.

## How agents stay awake

`clank wait` blocks until the calling agent has actionable work
(inferring author + role from the session binding). Each tool keeps
its loop differently — `clank setup`'s skills teach this, and
auto-mode drives it:

- **claude** — with a Claude Code that supports `asyncRewake`
  (2.1.223+), `clank setup` installs the ASYNC loop: the Stop hook
  itself parks the long-poll (no armed background task at all — the
  task manager can't reap what doesn't exist) and work WAKES the
  session as a system reminder. A PostCompact companion (also
  `asyncRewake`) parks the wait again after a compaction, which
  otherwise ends it. SubagentStop and SubagentStart companions report
  a subagent's stops and starts and return at once, which is what keeps
  a declared subagent attended while it waits on work of its own (see
  Background work). A SessionStart companion, installed in either
  mode, binds the session clank launched and delivers pending work as
  context after restarts and `/clear`. On older Claude Code the Stop
  hook parks the same wait synchronously, holding the turn open, and
  continues the session with the items; no background wait is armed in
  either mode. `clank setup` picks the mode from the installed Claude
  Code's version, and `clank doctor` flags drift between that and the
  installed hook.
- **codex** — its Stop hook long-polls `clank wait` in-hook and blocks
  with the items (the poll parks until work, the hook-runner
  ceiling, or the hook's own death). Remote chat uses the local Codex
  app-server control socket to start a turn, steer ongoing work, or
  release a completed turn whose Stop hook is still waiting. If that
  socket or Codex's experimental turn-list endpoint is unavailable,
  remote chat falls back to terminal input with a delay and a
  kitty-protocol Enter press. That fallback can leave a submitted
  message queued behind the held Stop hook; use the remote Stop button
  to release it.
- **grok** — native SessionStart binds the session; Stop checks the native
  background-task snapshot and requests one ordinary `clank wait` using
  `run_terminal_command` and `block_until_ms: 0` when needed. The wait connects
  directly to the shared monitor with the existing agent and session identity.
  The monitor rejects duplicate automatic waits; no tool arguments are rewritten.
  Grok's background completion carries the next work turn, and SessionEnd
  releases the binding. An idle wait adds no helper, watcher or polling cadence.
  Setup migrates existing Clank-owned hooks while preserving user hooks. See
  [the integration contract](docs/grok-integration.md).
- **opencode** (2.x) — the clank plugin long-polls in-hook when a
  session's execution succeeds and prompts the items into it; the agent
  never arms anything. One OpenCode service hosts every session and
  directory, and the plugin runs one loop per session, in that session's
  own directory. `clank doctor` says when a bound session has finished a
  turn but the plugin never reported it — usually an OpenCode that did not
  load the plugin — and when OpenCode's store has no such session, which
  `clank agent start` replaces. Launch
  repair also upgrades an existing setup-owned global copy, preserving local
  edits through the usual non-force ownership checks. OpenCode 2.x's interactive
  command takes no `--model`. A session keeps the model it was started
  on, but the shared background service ignores a per-agent config. So
  an agent that must start new sessions on its own model runs its own
  server, with the model in its environment:
  `clank agent add kimi --tool opencode --env
  'OPENCODE_CONFIG_CONTENT={"model":"moonshotai/kimi-k3"}' -- --standalone`.
  It resumes the agent's existing session, history included, and a fork
  prepares its child through the same server.
  OpenCode 2.1.4 unloads a location's plugins after an hour without session
  activity (`experimental.location_idle_timeout`), and clank's parked wait
  and recovery helper are the plugin's, so an idle agent would stop being
  woken. Every OpenCode process clank starts, the pane and each `opencode
  api` call, therefore gets `"location_idle_timeout": false` merged into its
  `OPENCODE_CONFIG_CONTENT` (the profile's, else the one clank inherited);
  a timeout the profile sets itself is kept, and content that is not a JSON
  object is left alone. A `--standalone` pane's private server takes it; the
  shared service takes the environment of whatever started it, so one
  already running, or a `--server` started elsewhere, keeps its own setting.
  `clank agent start --print` and `clank doctor` say which applies. When a
  nudge finds no recovery helper, `clank status` says so and names the
  unload as a possible cause: typing into the pane reloads an unloaded
  location.
- **agy** (Google's Antigravity CLI) — its Stop hook holds agy's loop, so
  clank never parks there: like Grok's, the Stop is a handoff answered at
  once. When the monitor holds no background wait for the conversation, the
  hook continues the agent once with
  `{"decision":"continue","reason":…}`, which agy injects as a system
  message asking it to run `clank wait` as a background
  `run_command` (`BypassSandbox: true`, `WaitMsBeforeAsync: 500`). A wait
  run in an agy or Grok session is that session's automatic wait; with auto
  mode off it exits at once rather than waiting manually. The wait
  connects to the monitor, and when there is work it prints the items and
  exits; agy wakes the idle agent with that output in a fresh execution,
  whose next Stop asks for the next wait. A wait that never registers is
  not asked for again at the Stop its own failure's wake ends, so one that
  cannot reach the monitor does not keep the agent turning. A wake prints
  at most 9,000 bytes, under the length at which agy cuts a command's
  output: the items that fit whole, which are recorded as delivered, and
  the rest left owed for the next wait. An item too long for any wake is
  never printed whole or recorded: the wake carries a one-line hint naming
  it and the command that prints it whole and records its delivery,
  `clank block read <name>` for a block answer and `clank events read
  <selector>` for an event; `clank wait --json` lists such items under
  `oversized`, each with that command. The item stays owed until that read
  delivers it. A
  launch or resume (`--conversation`, which runs no SessionStart) opens with
  a turn whose Stop asks for the wait. The conversation is identified by
  the `ANTIGRAVITY_CONVERSATION_ID` agy exports into its hooks and
  `run_command` shells. A Stop the person cancelled, an errored one, and a
  subagent's are left alone. agy tells the agent itself when a background
  `clank run` ends, so clank sends no run-ended notice of its own.

  clank reads the agent's turns from the transcript agy names in its hooks
  (`transcript_full.jsonl`): your message, a Stop hook's continuation, or
  agy's system message for a background task that ended while the agent was
  idle starts a turn, the model's answer ends it, and a step you cancelled
  with Esc ends it interrupted, which `clank status` shows as
  `INTERRUPTED`. The background wait itself never reads as a turn: an idle
  agent with its wait connected is idle, and one whose record shows a turn
  running is working whatever is connected. agy writes nothing when Esc
  cancels the model mid-answer, so that turn reads as open. Esc during a turn
  leaves the background wait running, but if it then exits, agy holds the
  wake until you type, and the work it printed reaches the agent with your
  next line. clank reads agy's input line, so a nudge or recovery types
  into an agy pane only while it holds an empty prompt (never a draft or
  `!` shell mode), and confirms it by the prompt's step in agy's record.
  agy records that step only when the prompt's turn starts, so a nudge
  queued behind a long turn stays unconfirmed and is never typed again.
  What was observed, and on which version, is in
  `docs/harness-support.toml`.

  agy 1.5.27 lets Stop hooks continue one execution ten times; from the Stop
  after the tenth it drops a `continue` without telling the model. Every
  wake from a background wait starts a fresh execution, and each spends at
  most the one continuation that asks for the next wait, so the cap is only
  a fallback, reached when every wake fails. clank carries a Stop at the cap
  to its monitor marked as capped, and the monitor answers it without
  delivering anything; with work owed, `clank status` says `waiting for you
  · agy's continuation cap`: type anything into it and the count starts
  again.

  agy's Auto mode, its default, runs the agent's commands in its terminal
  sandbox. Commands that only read and write the repo's `.clank/` work
  there, but two kinds fail with `Operation not permitted`: whatever reads
  clank's user-wide state in `~/.clank/` (`clank status` failed reading
  `~/.clank/config.json`; the agent library; `clank send --repo` into
  another repository), and whatever talks to the repo's monitor over its
  socket under `/tmp/clank-socks/`, which includes `clank wait`, `clank
  attend` and `clank run`. So the wait, and the skills' `clank run`, are run
  with `BypassSandbox: true`; agy 1.5.30's Auto mode started those without
  asking, after a few seconds' check of its own. A wait run inside the
  sandbox fails at once, and agy shows the agent that failure. In a mode
  that asks before every command, the `command(clank)` rule `clank setup`
  puts in agy's `settings.json` lets the wait, and every other clank
  command, start without asking you.

  Starting child teams by hand from an agy master hit the same walls:
  `clank agent add --repo <child>` (its roster write folds the repository,
  which reads `~/.clank/config.json`, and writes outside the workspace),
  `clank attend` (the monitor's socket) and `clank open` (zellij's socket)
  each failed in the sandbox and had to be retried outside it. `clank spawn`
  does all of it in one command, so ask agy to run that one command with
  `BypassSandbox: true`; nothing in it can work inside the sandbox, and
  clank never retries outside it on its own.

### A loop

A loop is a standing instruction for one agent, beneath its role. It is
the file `.clank/agents/<agent>/LOOP.md`: while it exists, every time the
agent ends a turn with nothing else owed it is woken with the file's
current text, re-read each time. Its role (a master's plan gate and
promotions, a reviewer's reviews) is owed exactly as without a loop, so a
reviewer on a loop still holds up the gate until it reviews. Deleting the
file ends it; `.clank/agents/` is never committed.

- `clank loop set [--agent <agent>] -m "<instruction>"` (or a name from
  `.clank/drafts/`) starts one, for the calling agent by default. Say in
  the instruction when it may be ended. A running loop is replaced only
  with `--replace`.
- `clank loop show` prints it; `clank loop end -m "<which condition was
  met>"` removes it and keeps the reason for `clank status` until another
  loop starts.
- The role's work, messages, events, a block's answer, run-ended notices
  and check-ins are delivered first; the loop waits behind them.
- Declared waiting holds the loop, and only the loop, until the waiting
  ends; newly owed role work cuts through it as it would without a loop.
  An attendance or a `clank run` holds it until it is cleared or its
  process is gone (its check-in is delivered, but is not the end), and a
  `clank wait --event …` or `--for` you run, which registers itself as a
  run of its own process, until it returns. The Stop hook and agy's and Grok's automatic wait are how the
  loop is delivered, not waiting.
- Its repetition is never escalated as unchanged work, and clank never
  types into an agent because of its loop. Auto mode off suspends it and
  keeps the file. A person's command waiting for the idle prompt goes
  first.
- `clank status`, the TUI and the remote show the loop's first line beside
  the agent's tier and the work its role owes, and a loop ended with its
  reason. The remote cannot set or end a loop yet.

### An agent's launch

Everything after `--` on `clank agent add` is the tool's own arguments, typed
exactly as you would type them to the tool, quoted once by your shell. `--env
KEY=VAL` and `--cmd <executable>` go before the `--`:

```sh
clank agent add web --tool codex --review standby \
  --env CODEX_HOME=$HOME/.codex-web -- --no-daemon
```

`clank agent config <name>` shows an agent's launch profile and the command
`clank agent start` would run, even while the agent is running. Given `--cmd`,
`--env` or `-- <args>`, what you write is the agent's whole new launch, with
nothing kept from before; `--clear` goes back to the bare tool. The agent keeps
its role, session and pane, and the change applies from its next start.

`--model <model>` and `--effort <effort>` pin the model and reasoning effort an
agent starts with, on `clank agent add`, `clank agent config` and `clank team
agent add`. Each is passed in the tool's own launch setting, on fresh,
resumed and forked starts alike: Claude's `--model`/`--effort`, Codex's
`--model` and `-c model_reasoning_effort="…"`, Grok's
`--model`/`--reasoning-effort`, agy's `--model`/`--effort`. OpenCode's TUI
takes neither, so a pin for it is refused; set its model in its own config.
An effort the tool lists none of (Claude's and agy's lists, in `--help`) is
refused, as is a pin beside `-- <args>` that already choose the same thing.
Every refusal comes before anything is written.

On `agent config`, a pin is its own setting: a new `-- <args>` keeps it, and
`--clear-model` / `--clear-effort` drop it, so the tool's own default applies
again. With no pin nothing is passed, and the tool's own configuration
decides: a bare Codex launch runs whatever its config.toml names at that
moment, which an interactive model switch elsewhere may have changed. A clone
keeps its source's pins. docs/harness-support.toml records each tool's flag
and how it was checked.

`clank agent list` (a MODEL column, and `--json`), `clank status` and the TUI's
agent rows show the pin beside the model the bound session's own record last
named (Claude's transcript, Codex's rollout, Grok's events, agy's transcript),
with when. That is the model a past turn ran on, not the live one: a turn
older than the session's latest start is marked so, a record clank cannot find
or read says `model unknown` and why, and OpenCode's is always unknown. A
difference is shown, never acted on.

clank always starts Codex with `--no-daemon`, adding it when the launch doesn't
already have it. Codex's shared app-server daemon runs every attached session's
hooks and shell commands in the environment of the pane that first started it,
so a session hosted there reads as that pane's agent.

clank starts Claude with `CLAUDE_CODE_DISABLE_AGENT_VIEW=1`. Agent view's
daemon moves a running conversation into a background worker and keeps a
spare Claude warm in the agent's directory with the agent's environment, and
that spare's start reads as the agent's. Remote Control has its own switch and
keeps working. A launch's `--env CLAUDE_CODE_DISABLE_AGENT_VIEW=0` turns agent
view back on for that agent. Reattaching an existing background conversation
enables agent view for the attach client so it can recover that session.

Keep the launch line to the few flags that select a configuration. Structured
tool configuration (MCP servers, feature switches, allow-lists) belongs in the
tool's own config file, or in a per-agent home (`--env CODEX_HOME=…`) when only
one agent should have it.

Auto-mode is per-agent (`clank auto on|off|status`), inheriting a
user-global default (`~/.clank/config.json`'s `"auto"`) when unset —
`clank doctor` shows the effective value with its provenance.

The Stop hook counts how many times in a row it delivers the same items to an
agent's session.
- **What counts:** only continuations it actually sent. Peeks, inspection,
  reconnects and failed sends never count.
- **Duplicates:** a Stop is placed by the agent's own record when the hook is
  invoked (Claude's newest turn, or Codex's newest turn event), never by what
  the agent said. A Stop placed at or before one already counted is not counted
  again. OpenCode keeps no such record, and agy's names turns but no
  boundary a Stop is placed at, so on those each continuation counts.
- **Escalation:** from the fourth unchanged delivery the message adds the count,
  and says:
  - ending a turn does not discharge pending work;
  - the user's latest instruction, any explicit pause, and the stated reason for
    a rejected action are followed;
  - background work is attended (`clank attend <name>`, `clank run`) rather
    than waited out by ending the turn;
  - what discharges each item, one line per item, and where a real dependency
    on a person goes: on the master's plan step, `clank block ask <name> -m
    "…"`; on a reviewer's review, REQUEST_CHANGES; on another agent's event,
    `clank send --master`. Only the master raises blocks.

  A block pauses review work only; messages and events are still delivered.
- **Resets:** the count resets when the items, the session, or the blocks (which
  are among the items) change. A standing block does not reset it. On Claude, a
  turn that Claude records as a person's also resets it; elsewhere a turn of
  unknown origin never does.
- **Status:** `clank status` shows `repeating: <agent> → same items delivered N
  times` while the count is at or past four.
- **Limits:** only the wording changes; every item is still delivered. Grok hands
  work over through its own wait and is not counted.

A Claude agent that asks a question (`AskUserQuestion`) is recorded as asking
from the moment it asks, with or without a browser attached. `clank status`
shows `asking you: <agent> → "<header>"`, and the TUI and the remote status
show the same. While the question is pending, stall notices and failed-turn
retries hold. The question is over when it is answered, dismissed or cancelled
in the terminal, when its turn ends or fails, when a newer prompt begins, or
when its session is no longer the agent's.

An agy agent showing its permission dialog for the command it recorded is
recorded as asking the same way, with or without a browser attached, until agy
records what became of the command or its session is no longer the agent's.

### What a row says of an agent

Every state the monitor publishes about an agent rests on something it
holds. Nothing is shown because nothing else matched.

- **`working <age>`**, with the spinner in the TUI: the agent's latest turn
  is open in its harness's record, its Stop hook has not reported that turn's
  end, and the record moved inside `recovery.stall_warn`. An open turn with
  none of that reads `turn open <age>`.
- **Nothing** (the resting row), and `waiting for work` in `clank status`:
  the turn is over and a waiter of the agent's session is connected to the
  monitor, so the next thing it is owed is handed straight to it.
- **`unreachable <age>`**: the turn is over and no waiter is connected. Dim
  when the agent is owed nothing, bright red when it is owed work. The age
  runs from the later of the turn's end and the last waiter going, and reads
  `age unknown` when a monitor finds the agent already that way and nothing
  on disk dates it. A turn that ended
  less than 20 seconds ago is not called unreachable yet: its Stop hook is on
  its way to park.
- **`unknown`**: there is no current state for the agent (no monitor, or one
  that has not published since the binding changed), its record cannot be
  read, or its monitor has served for less than about half a minute and
  cannot yet tell a waiter that has not reattached from one that is gone.

A Stop hook's report is evidence that the turn is over whatever the harness's
own record says: Codex keeps a turn open in its rollout for as long as its
Stop hook runs. The report is kept in the agent's turn state
(`.clank/agents/<label>/state.json`, `bound.turn.stopped`), against the turn and the place
in the record the hook read, so it survives a monitor restart. It stops
counting as soon as the record shows a newer turn or more of the same one,
and when clank delivers something to the agent. When the hook cannot place
the Stop (a turn so long that its start is beyond what the hook reads back),
the report is kept all the same, with the record's file and length as the
hook saw them: the turn is over while the record is still exactly that, a
newer turn is running again, and the stopped turn whose record has changed
since the hook read it, or whose hook did not say what it saw, reads
`unknown`. It is never `working`, and never nudged as idle. A session start or a
compaction is never such a report.

Only a connection the monitor holds makes an agent reachable: a wait or a
parked Stop hook of the session and tool its label is bound to now. The TUI,
`clank status --watch`, a recovery helper, a wait from a session since
replaced, and anything a waiter wrote to disk about itself do not.
`clank status -j` carries the value under `agents[].state.state.reachability`:
`{"by":"waiter","since":<unix seconds>,"build":"<the waiter's build>"}`,
`{"by":"none","since":<unix seconds or null>}` or `{"by":"unknown"}`.

An unreachable agent that is owed work is recovered at once as an idle agent
is (below), without waiting out the stall window, and under every guard a
nudge always has. A Grok agent in that state is shown `unreachable <age> · not
nudged` and is never typed at: typed input cancels a running Grok turn, and a
missing waiter is not permission to type. It is reachable again when its next
turn arms its wait.

### When nothing is delivering

The monitor keeps, for each agent, a ledger of what it is owed: every item,
whether a pending block withholds it, since when it has been owed, and
whether it reached the session bound now. An agent that is owed something is
always in one of four cases, and `clank status` says which:

1. **Hands off, with the reason.** Auto-mode is off, the agent has an open
   harness question, it is attending work, its turn was interrupted, or clank
   has no nudge to send (`not nudged: …`, `waiting for you`). A repository
   block withholds review work; unrelated events and messages remain owed.
2. **Being delivered.** A wake has been handed to the agent's hook, which
   has a minute to answer for it. After that it was not delivered.
3. **Working.** Its turn has not ended and has been silent for less than
   `recovery.stall_warn` since it was last owed or delivered something, or
   its harness is retrying the turn itself.
4. **Recovering**, as below.

An item the bound session has not received for `recovery.stall_warn` reads
`UNDELIVERED <age> · <what>` in red in the agent's row, whichever case it is
in. A receipt from a session the label is no longer bound to counts for
nothing. `clank status -j` carries each agent's oldest owed item under
`state.owed`: its `age` in seconds (`null` when no record dates it), `kind`
and `delivery`. Ages and silences are read from what is on disk (the item's
own record, a block's answer, the session's receipts, the record's last
write), so restarting
the monitor moves none of them.

- **Idle.** An agent whose turn ended with work still owed, or that was bound
  and has not run a turn yet, is nudged after a
  settle time (3 minutes), then once more 15 minutes later, then shown as
  waiting for you.
- **A lost wait.** When the agent's parked wait ends without delivering
  anything (its harness restarted, a compaction, a killed hook), the agent
  has no waiter from then, and that is all the loss says. Its turn is over
  only if the Stop that wait reported still stands against the record; then
  it reads `unreachable <age>` and is nudged like an idle agent. If the
  record has moved on, the turn is running or unknown and is treated as that.
- **Silent.** A turn that reads as running but whose record has not grown for
  `recovery.stall_warn` (default `40m`) is warned about (`silent 40m —
  nudging in 5m`, in the status line and the timeline), then nudged once
  `recovery.stall_nudge` later (default `5m`). The nudge's interrupt key can
  stop a tool that really is still running; the warning is the chance to
  prevent that. `off` turns either off: no watchdog, or a warning only.
- **Unreadable.** An agent whose record cannot be read is nudged at most
  once per `recovery.blind_nudge` interval (default `off`, leaving it to you).

Set these with `clank config <key> <value>` for the repo, or with `--global`
for every repo (`~/.clank/config.json`); a repo value shadows the global one.

## Opening a commit's files

On a commit's page in `clank tui`, ↓ past the buttons walks the files the
commit changed, then the message beneath them; Enter on a file opens it in a
floating zellij pane that closes when its program exits. It opens the file as
it is in the worktree. A file gone from the worktree opens as a read-only copy
of the commit's version, named `<name>@<short sha>.<ext>`; one the commit
itself deleted has no version there, and the page says so. A path that leads
out of the repo, through a link or otherwise, is refused.

Markdown opens in `glow -p` or `mdcat --paging`, or, with neither installed,
as a page clank renders and hands to your browser. Anything else opens in
`$VISUAL`, then `$EDITOR` (split into words as git does, never run by a
shell), then the first of `nvim`, `vim`, `nano` and `vi` installed. To choose
per extension, write `open` in `~/.clank/config.json` or the repo's
`.clank/config.json` by hand; each value is the program's words, and the
file's path is added last:

```json
{ "open": { "md": ["nvim", "-R"], "rs": ["hx"] } }
```

A program named here or in `$VISUAL`/`$EDITOR` that is not installed is
reported, not replaced. Outside zellij the page says it cannot open a pane.

## Extra wake sources

Standing wake sources are managed with `clank events watch`. By default they
belong to the **master role**, including when added from an unbound human shell
or a reviewer's session:

```sh
clank events watch add '{"kind":"github","repo":"o/r","watch":[{"pr":{"events":["ci_passed","ci_failed"]}}]}'
clank events watch list          # master scope, numbered from 1
clank events watch list --all    # every target and current recipient
clank events watch remove 2
clank events watch add --author worker '{"kind":"command","name":"build","command":["build-events"]}'
clank events watch transfer --from-author claude 1  # legacy watch -> master role
```

`add` takes the same source JSON as `clank wait --event`. `--author <label>`
explicitly pins a watch to a named agent; `--author master` means the agent
literally named `master`, not the role. `list` and `remove` default to the same
master scope. `list -j` returns objects with `n`, `target`, `recipient` and
`source`; an unassigned recipient is `null`. An invalid source, or one its
recipient already receives from another watch or its own declaration, is
refused without a config write, and the error names that producer. New named
targets must be on the roster. An unknown entry number is refused; use `list`
in that scope.

`transfer N` moves an existing watch to the master role; `--from-author` selects
its old named scope, even after that agent left the roster, and `--author`
selects a pinned destination instead. Transfer retains the source definition,
log, acknowledgments, GitHub cursor and baseline, and timer progress. Legacy
per-agent `wait_events` stay pinned until explicitly transferred. Repository
watch targets live in `.clank/config.json` and use the roster's transaction lock.
Removing a repository watch retains its history; adding it again creates a new
watch with fresh state. Use transfer to change recipients without losing state.

A master change routes pending and subsequent work to the new master without
restarting unchanged producers, and is never refused because of watches. When
it leaves the new master receiving one source twice, one producer hosts it: a
repository watch over the agent's own declaration, and the lower watch ID over
another watch. The other ingests nothing new while its log, cursor and
unacknowledged events stay its own, owed under its own key; `clank status`
names each such suppression, and it lifts when the master changes again.
Already handed-off work cannot be recalled:
the old agent may finish its action or acknowledgment while the new agent sees
the same pending row. Both acknowledge the same log, so an acknowledgment is
shared, but external actions are **at least once**, not exactly once. An
in-flight producer still appends to that same log. With no master, ingestion
continues and pending events wait; status and the TUI show the unassigned watch.
Messages and temporary `clank wait --event` sources keep their existing routing.

### Scheduled and recurring events

An agent can declare a native timer:

```sh
clank events watch add '{"kind":"timer", "name":"check-deploy",
  "due_at":"2026-10-04T09:00:00+11:00",
  "content":"Check the deployment and report the result."}'
```

Timers default to one-shot occurrences, with a nonempty name and an absolute RFC3339
deadline containing an explicit UTC offset. Deadlines must be at or after the Unix
epoch, with whole-second precision; `.000` is accepted, nonzero fractions and leap
seconds are refused. Duplicate timer names in one scope are refused. Equivalent
offset spellings identify the same instant.

Add `"repeat_every":"24h"` to repeat on a fixed elapsed-time interval. The duration
uses positive whole seconds: a bare number, `s`, `m`, or `h`; zero, empty values,
fractions and unsupported units are refused. `due_at` anchors the first occurrence;
restart and acknowledgement never reset that phase. This is not cron or a timezone
calendar: 24 hours remains 24 elapsed hours across daylight-saving changes.

Both one-shot and recurring schedules catch up when Clank next arms after offline
time. Recurrence accepts **one** catch-up event for the elapsed slots, even after
years offline. While that event remains unhandled, later ticks coalesce without
new events or scheduled wakes. Reading it or sending a wake receipt is not completion.
Acknowledgement covers all slots through its recorded durable timestamp, including
ticks that elapsed while work was pending; the next deadline is the first anchored
slot strictly after that boundary. An exact-boundary acknowledgement covers that
slot. This avoids an immediate replay storm after completing a long-running task.

CLI/hook hints and log/TUI detail show the accepted snapshot's count, represented
due range and interval. Web event state and JSON retain the complete `recurrence`
metadata: normalized generation descriptor/ID, `first_slot`, `last_slot`, and `count`.
The original content remains lossless. The count is frozen at acceptance; additional
pending ticks are covered by acknowledgement without rewriting the delivered event.

An armed wait wakes at the deadline with a `timer_event` and a qualified selector.
Handle the task, then run `clank events ack <selector>`. Reading or receiving it does
not acknowledge it. Unhandled accepted events survive removing their definition and
restart; acknowledging an occurrence prevents it firing again with the same name and
deadline. Editing the deadline creates another occurrence; changing only its content
does not replace already-accepted work. Removing a future definition cancels it when
the monitor observes the edit. Invalid edits retain the last accepted host and emit
a diagnostic; a valid empty `wait_events` array removes its future schedules.
For recurrence, changing the anchor or interval creates a new generation. Accepted
old-generation work still needs acknowledgement, which cannot suppress the new
generation. Restoring an identical definition resumes after its proven coverage.
Storage does not grow per missed tick: compaction keeps one coverage record per
generation, pending work and bounded recent display history. Removed generations
keep small coverage tombstones so restoring them cannot replay completed work;
the number of distinct historical definitions can therefore grow storage.

Timers added without `--author` follow the master role across roster changes.
Timers explicitly assigned with `--author`, and legacy per-agent timers, stay
with that named agent unless transferred. An invocation-only
`clank wait --event '<timer JSON>'` has a separate identity for each wait call and
applies only to that invocation. `clank wait --peek` reports accepted work without
arming or ingesting a future or overdue definition.

The existing monitor owns one native deadline set per author; the local fallback
owns one per wait. Each waits until its nearest deadline, with no timer subprocess,
task per timer, clock polling, or additional permanent service. Local/invocation
config edits apply on the
next arm. With no monitor or armed wait, a timer cannot launch an agent at its due
time: it catches up when Clank next arms. Clock movement backwards is rechecked before
acceptance; a forward jump is observed at the currently armed monotonic deadline or
next configuration rearm, without periodic clock checks.

A timer does not install or start an agent provider, and adds no polling.

Nothing clank runs locally polls; only GitHub sources do, since GitHub has no
push channel to a local process. The repository watcher uses the platform's
native file events and fails with an error rather than falling back to
polling. The monitor has no heartbeat: it does work when the repo changes, a
client connects or leaves, a process it watches exits, clank is installed, or a
deadline it holds (a timer, a check-in, recovery's next step, a retry after a
failure) falls due. Its watchdog is armed only while it is handling something
or retiring, and a waiting `clank wait` or hook learns the monitor is gone from
its socket closing. A wait following another's command or GitHub source wakes
when that source's log changes or its lease comes free.

Long-lived processes pick up an install on their own (see Upgrading). Mixed
versions writing the same repo, and downgrades, are unsupported.

- `clank wait --peek` — non-blocking, side-effect-free "is there work
  right now?" probe.
- `clank wait --for commit|finished|stopped` — OBSERVE a repo (often a
  foreign one via `--repo`) instead of waiting for your own work. To wait
  on child teams, attend them instead (`clank attend --child <dir>`): your
  one wait then covers every child.
- **Extra wake sources** (`clank events watch add '<json>'`, or
  repeatable `--event '<json>'` for one wait): `github` entries watch any repo
  (PRs opened/updated/merged, comments, issues, branch pushes — your
  own actions filtered by default — and CI conclusions,
  `ci_passed` / `ci_failed`), and `command` entries run an argv that
  streams JSONL events (see the reply protocol below). `"prs":[7,9]` scopes a watch to named PRs —
  every kind that names one, comments and updates and merges and CI
  alike; `pr_opened`, issues and branch pushes are outside it. A watch can carry a `"prompt"`
  — operator instructions stamped onto every wake item it produces,
  telling the agent exactly how to react:

  ```json
  { "kind": "github", "repo": "o/r", "events": ["pr_comment"],
    "prompt": "Triage the comment; reply on the PR, then ack." }
  ```

  A watch can instead select by **object**, which scopes an object's
  events together and lets a filter sit on the events it describes:

  ```json
  { "kind": "github", "repo": "o/r", "watch": [
      {"pr": {"numbers": [603], "events": ["review_submitted", "comment"]}},
      {"pr": {"events": ["opened"]}},
      {"branch": {"names": ["main"], "events": ["push"]}} ] }
  ```

  Clauses UNION — an event any clause admits wakes you once — so two
  clauses is how two events get different filters. `numbers` scopes
  every event beneath it, where the flat `prs` leaves `pr_opened` out;
  the shapes therefore mean different things and a watch uses one or
  the other, never both. `review_submitted` is its own event, never
  filtered by `include_own_actions`: submitting a review is the act a
  team waits on, and the login that drafts review comments is usually
  the one that submits them.

  The prompt is presentation config, never stored in the event log:
  editing it retitles the standing intent for already-logged
  unhandled events (per-kind granularity = split the watch). This is
  the building block for a "controller" repo whose agents manage other
  repos — the `clank-master` skill documents the pattern.

  **How a github watch hears about things.** Every watch polls.
  GitHub offers no subscription API, and its webhooks need a public
  endpoint, so reading is the only way in:
  - **It reads both halves when it starts** — GitHub's repository
    event feed, reconciled against the inbox, and for a CI watch every
    PR in scope's checks — **and then every 60 seconds.** Set
    `"poll_interval": "5m"` on the watch to change the cadence; GitHub's
    `X-Poll-Interval` header wins when it is longer. An unchanged feed
    answers `304` to the ETag-conditioned read, which costs no rate
    limit.
  - **A failed read is retried with backoff** — the login, the network,
    half a page, a rate limit's reset — and polling never stops while
    the monitor hosts the watch.
  - **You can see it.** `clank status` and the TUI's sources row show
    each watch polling and when it last completed a check, and turn
    bright red with the reason when a read fails or no poll has
    completed for three intervals.

  **How timely events are.** PRs, comments and reviews come from
  GitHub's repository events feed, which lags real activity by 30
  seconds to six hours and keeps a bounded history
  (https://docs.github.com/en/rest/activity/events#list-repository-events);
  clank's poll adds at most one interval on top. CI conclusions are not
  in that feed: they are read from each watched PR's checks, so they
  arrive within about one interval of GitHub reporting them.

  What the github sources need: a token, from `GH_TOKEN` /
  `GITHUB_TOKEN` if set, else from one `gh auth token` call — the only
  thing clank runs `gh` for. With neither, the source waits (loudly,
  fail-closed) rather than reading unauthenticated. `fork create --pr`
  reads the PR's title over the same session.

  Every ingested github event lands in a per-agent **inbox**
  (`.clank/agents/<label>/events/`, a write-ahead log) before it wakes
  anyone, and stays *unhandled* — re-waking the agent on every arm —
  until acked with `clank events ack`. That makes presentation
  at-least-once. Sources run in the repo's monitor for every roster
  agent whether or not it is waiting, and events that fired while no
  monitor ran are caught up by its first poll when it next starts,
  within the feed-lag limit above. CI conclusions are not in that feed: they are
  read from each watched PR's checks, and a read keeps only what it
  sees, so a build that went red and was replaced by a green one
  between reads, or while no monitor ran, is not recoverable.
  `clank events list` / `show` inspect metadata; `events read` delivers content; the `clank-github` skill
  teaches agents the react-then-ack loop.

Command producers write one JSON object per stdout line, with an `id` unique
within their source, and optional `content`, `kind`, `at` and `requires_reply`.
Replaying an ID preserves its original event. Clank runs each producer in a
process group it owns, and ends that whole group — TERM, a short grace, then
KILL — when its host stops, including on SIGTERM or SIGINT. If the host was
SIGKILLed instead, the next host to take the source ends the old group before
starting its own. A producer need not watch for its parent's death.

A producer that exits is started again at once. One that keeps failing, three
runs in a row each shorter than a minute, is reported to its agent once and
then keeps being restarted, waiting 30s before the next try and twice as long
each time after, up to 5m; status and the TUI show it as failing and when it
retries, and `r` on its page restarts it now. A run that lasts a minute ends
the streak. A previous group that cannot be confirmed gone holds off
the next start until one of its processes exits or its `.producer` record
changes.

The monitor restarts a source only when its own entry changes: editing,
adding or removing another source or a timer leaves it running. A source it
stops — edited, removed, restarted from the TUI, or its agent off the roster —
gets TERM and then its `stop_grace` to finish, with its output still read and
logged, before KILL. A group whose work ends in time is never sent KILL, and
its replacement starts only once it has ended. `stop_grace` is a duration
(`"30s"`, `"2m"`, at most `"1h"`, `"0"` for none) and defaults to `"10s"`:

```json
{"kind": "command", "name": "signal", "command": ["signal-feed"], "stop_grace": "30s"}
```

When the host itself goes, every source's grace runs inside one drain
shared by all of them and is cut short by it: 10 seconds when a monitor loses
its lease, retires a stale build, or is sent SIGTERM or SIGINT, and the same
for a `clank wait` sent either; 1 second when a newer clank asks a monitor to
hand over.

To ask for an answer, configure the source with a separate reply handler:

```json
{
  "kind": "command",
  "name": "questions",
  "command": ["question-backend", "subscribe"],
  "reply_command": ["question-backend", "answer"]
}
```

The producer can emit:

```json
{"id":"question/42","content":"Which option?","requires_reply":true}
```

Use the selector printed by `clank events list` or the wake:

```sh
clank events ack command-questions-<hash>@1 --reply 'Use option B.'
```

Plain acknowledgement, including bulk or TUI acknowledgement, refuses an
event requiring a reply. The TUI shows the CLI recipe; it has no reply editor.
`--reply` takes one event selector and a nonempty answer; the supplied text is
preserved verbatim. Ordinary command events can also receive an explicit reply
if they have a handler. Messages also support replies as described below;
GitHub, timer and other backends refuse `--reply`.

Clank invokes `reply_command` directly with its configured argv, without shell
interpolation or added arguments. Stdin carries one JSON object, then EOF:

```json
{"version":1,"id":"question/42","reply":"Use option B.","author":"codex","idempotency_key":"<opaque stable key>","acknowledge":true}
```

`acknowledge` is true for the event's one answer (`events ack --reply`) and
false for each further reply (`events reply`, below). The answer's key is the
same as it always was; a further reply's key is its operation ID, so a handler
tells a retry (same key) from another reply (new key). What a further reply
means is the handler's business.

The original producer ID and answer can contain Unicode, slashes or newlines.
The handler receives the producer's saved working directory and resolved
`CLANK_SOURCE_STATE_DIR`. These and its argv are captured with the event, so
editing the source configuration cannot redirect an outstanding reply, and an
invocation-only `--event` source remains answerable after its producer ends.
A missing handler leaves a required event owed, with a diagnostic; configure
the handler before emitting such events.

The event log durably stores an immutable reply intent before delivery. Exit
zero accepts the answer; acceptance and acknowledgement share one durable log
record. Failed launch, nonzero exit, blocked stdin or a hanging handler leaves
the event unhandled. The callback and its process-group cleanup have a total
five-second budget, with bounded diagnostics. Reply commands to the same saved
backend are serialized by one nonblocking lease, keeping its callback count
bounded. A concurrent submission is refused. After failure or interruption,
retry explicitly
with the original answer; different text is refused while that intent exists.
`clank events read <selector> --json` includes the saved reply and acceptance.

Any event whose backend takes replies — a message, or a command event with a
saved `reply_command` — also takes any number of further replies:

```sh
clank events reply command-questions-<hash>@1 -m 'Still working on it.'
clank events reply command-questions-<hash>@1 --operation <printed-id> -m 'Still working on it.'
```

`events reply` never answers, completes or reopens the event, before or after
its acknowledgement; a required event still needs its `--reply` answer. Each
invocation without `--operation` is a new reply, even with identical text.
Its intent is stored before it is sent and stays pending if delivery fails or
is interrupted; retry it with its printed operation ID and the exact text,
which resends that reply and never a new one, and sends nothing once it was
accepted. Changed text, or an unknown or pruned operation ID, is refused.
`events read` and its JSON list an event's replies (`replies`) with their
operation IDs and pending or accepted state.

Message replies use concrete agent destinations:

```sh
clank send --repo /destination --to worker --reply-to coordinator --reply-repo /origin -m 'Please investigate'
clank events ack messages@7 --reply 'Investigation complete.'
clank events reply messages@7 -m 'A further finding.'
clank events reply messages@7 --operation <printed-id> -m 'A further finding.'
```

`--reply-to` requires an answer before acknowledgement. Without `--reply-repo`,
the reply agent belongs to the invoking repository, independently of send's
destination `--repo`. The concrete agent and canonical repository are captured;
master changes do not retarget the answer. An unbound person can specify this
endpoint. Ordinary agent messages can receive a reply using their saved sender
metadata, without becoming reply-required; a human message needs an explicit
reply endpoint.

`events ack --reply` stores one immutable acknowledgement reply. The destination
must accept it durably before the original is handled. Retry with identical text;
different text cannot replace that acknowledgement. `events reply` sends further
replies as for any replyable event, each as a new message.

Message delivery is deduplicated across the destination/source commit gap. A
small destination receipt pin survives inbox acknowledgement and body compaction
until source acceptance is saved; cleanup failures leave acceptance intact and
can be retried explicitly. Reply commands use a single nonblocking author lease,
short local writer locks and no idle retry worker or polling. New replies do not
inherit the original message's reply obligation.

Reply-required messages use a version-2 inbox record that older readers cannot
treat as plain-ackable work.

Accepted replies appear in the timeline with a `✉` mail badge, their
destination (`→ @agent`, with the repository's path when it is another one) and
subject; the sender is in the event's details. A reply within the same
repository merges with its recipient's inbox copy; only recipient copies count
as pending work or ack targets. External replies carry the `→` sent mark
locally, even if that repository is unavailable, without fetching it or
claiming the recipient woke or acknowledged.
A reply to a command backend is part of the event it answers, not a timeline
entry of its own. The event's row is marked `↩N`, where N counts the replies its
logs retain, followed by `+` when older accepted ones were pruned and by how many
are still pending. Its page lists each reply: its agent, when, pending or
accepted, its operation, and its full text. Once the event itself has aged out
of the log, an accepted reply stays visible as one entry, "↩ reply to an earlier
<source> event", with the source's icon.
In the TUI, open the reply to read its full body, endpoint, operation ID and
original-message link. `clank log --json` preserves those fields as structured
data. Pending reply intents remain visible in event detail and are not shown as
sent timeline entries.

Command-backend callback attempts are **at least once**: a crash after backend acceptance but
before its local record can repeat delivery. The backend must persist and
deduplicate `idempotency_key`, return zero for a previously accepted identical
submission, and refuse conflicting content for that key. The author, key and
text remain the same on retry. Copies sharing the same resolved source key,
producer ID and saved route use one answer transaction and callback; a further
reply belongs to the copy it was sent from and acknowledges none; same-named
sources with different routes remain independent. A recorded acceptance lets
an interrupted fanout finish retiring other copies without another callback.

Replies add no idle worker, watcher or periodic retry. An explicit command
owns delivery and cleanup. A later explicit retry checks any saved callback
owner by kernel process birth identity before ending a surviving process
group; uncertain ownership refuses a new launch and names the record to inspect.

Events may request **best-effort interruption** while retaining normal inbox
delivery. For a message:

```sh
clank send --to grok --interrupt -m "Please switch to the new task"
```

Set `"interrupt": true` on a command, GitHub or timer source to request it for
newly accepted events. A command producer line can override its source default
with `"interrupt": true` or `false`. The default is off. The chosen value belongs
to the persisted event; changing configuration or replaying an ID does not change
old events. Baseline history and source-failure notices never interrupt. Timers
request interruption only when an occurrence becomes due, including catch-up.

An interrupting source should describe its events with `"interrupt_message"`, and
a command producer line can override it. After the interruption, Clank submits
that text followed by the selector of each event, the selector that
`clank events read` and `clank events ack` take:

```json
{"kind": "command", "name": "voice", "command": ["voice-feed"],
 "interrupt": true, "interrupt_message": "Interrupted for new voice message"}
```

That produces `Interrupted for new voice message: command-voice-7f9bc9f9@15`.

- **Several events in one interruption:** each description is listed with its own
  selectors, groups joined by `; ` and capped with `+N more`.
- **Events with no usable description** are listed as `New events`. A description
  is usable if it is one line, contains no control characters, is not empty, and
  is at most 200 characters.
- **An unusable description** is never typed into a pane, and never stops its
  source or its events. `clank doctor` and the monitor report it, as they do a
  missing one.
- **The description is recorded with each event,** like `interrupt` itself.
  `clank events read <selector> --json` shows it as `interrupt_hint`.

The monitor initiates requests without requiring an armed waiter. One recipient's
pending eligible events coalesce into one request; the sender uses the same ledger
when sending an interrupting message without a monitor. Codex first tries the
bound thread's native control socket, selected from the target launch profile.
It requires an already-loaded thread with a matching repository, rechecks the
binding before control, interrupts the exact active turn and confirms that turn
ended with one read before submitting the inbox hint. It never resumes a thread
or polls for completion. Relative profile paths with unknown launch cwd are
refused. A read-only preflight failure permits verified terminal fallback;
uncertainty after native control forbids a second transport attempt.

The agent's pane first receives Escape, then a brief inbox instruction.
`clank nudge` uses the same interrupt-then-submit sequence with your message and remains independent of
hook and binding health. Interrupting first is what lets an IDLE agent keep the
message: submitting first started a turn that the interrupt then cancelled, and
the interrupt key is inert at an idle prompt for every supported provider. For
a BUSY agent the terminal path is best-effort. The message follows the interrupt
directly, and what happens to input arriving while a turn is still being
cancelled is up to the provider. Claude documents that input submitted while
busy is queued and sent after Escape; for Codex it is not established. If the
interrupt's delivery is not confirmed, no message is submitted. The key may
still have landed, so the failure is not reported as safe to repeat. A message
whose submission is unconfirmed is never resent automatically. Accepted
terminal bytes are not proof that a subprocess stopped or an event was read.

Interruption does not copy event contents into a second prompt, acknowledge work,
supply a required reply or create a wake receipt. Missing/unverified transport
preserves ordinary delivery. There is at most one automatic attempt for each
logical event; replay, reconnect and idle monitor beats do not retry it. A crash
or deadline may leave an unconfirmed attempt, which also does not retry.
`clank events show <selector> --json` includes `interrupt` and `interrupt_attempt`.
The interruption path adds no watcher or idle polling. Claude
uses terminal control. Grok's, OpenCode's and agy's panes are never typed into; OpenCode's
server API has cancellation, but Clank has no verified attachable endpoint for a live
TUI. No separate provider process/server is started to control a persisted session. Without a
verified transport, pending work is delivered through the ordinary wait/hook.
An already-armed local wait emits its normal context directly; it needs no detached
interruption helper. Wake receipts and required replies keep their normal meaning.

Event timelines use `?` for an event that has not been woken, `✓` for a wake
that has not been acknowledged, and `✓✓` for acknowledgement. After the mark
comes the event's icon — `✉` for a message, a source's configured `glyph`, or
a default for its kind — then who it is for: `@codex`, or `@claude,codex` when
several agents hold it, and `@?` when that was never recorded. A wake proves successful output and flush to
an agent's delivery adapter or explicit `events read`, not understanding or
completion. Merely opening the timeline, inspecting events, or running a plain `wait`/`wait --peek`
does not mark them woken. Legacy acknowledged events get double ticks; pending
legacy events remain `?` until a real wake or explicit read.

Clank records the first wake for each exact inbox copy in its existing WAL.
Generic Codex, Claude, OpenCode and agy continuations, Claude, Codex and agy SessionStart
context, the native Grok and agy background waits, and explicit event reads record
successful delivery after flush and binding validation. Failed output or stale
sessions leave the state unchanged. A crash or storage error after output can conservatively leave `?`;
the event stays owed, and a later real wake can record it. Callback configuration,
callback failure and callback budgets do not control this local evidence.

Merged entries show `✓✓` only when all local recipient copies are acknowledged.
If any pending recipient has no wake evidence, the entry remains `?`; otherwise
it shows `✓`. Detail and structured JSON retain each recipient's own `woken_at`
and acknowledgement. Pre-watch history stays distinct. Accepted outbound-only
replies show `→` for Sent: local custody never claims that an external recipient
woke or acknowledged. Display does not scan the destination repository.

Wake evidence adds no polling, process, idle timer or retry queue. Each actual
wake batches its new stamps under one short lock/read/file-and-directory sync per
source. Repeated wakes append no new stamps. Compaction retains evidence only
while its exact inbox copy is retained, including recurring timer occurrences.

Command sources can opt into **wake receipts**, independently of replies. Add
`receipt_command` to an agent's configured `wait_events` source:

```json
{
  "kind": "command",
  "name": "voice",
  "command": ["voice-backend", "events", "--flag"],
  "receipt_command": ["voice-backend", "receipt", "--flag"]
}
```

A receipt means Clank successfully wrote and flushed a hook wake or an explicit
`events read` containing the event. It does not prove that the provider accepted the continuation or that the
model read or completed the instruction. It never acknowledges an event, submits
an answer, or completes backend work. Receipt handlers should record delivery/read
metadata only. Unfinished
work remains owed and can still reach a replacement master.

Clank invokes exactly the configured argv, without added arguments or an implicit
shell. Stdin is one JSON object, followed by EOF:

```json
{"version":1,"kind":"wake","source":"voice","author":"codex","ids":["utt/42"]}
```

`ids` contains original producer IDs, preserving slashes, Unicode, quotes and
newlines; these are not the selectors used for event acknowledgement. A wake batches
and deduplicates IDs per source. Exit zero accepts the receipt batch. Handlers must
consume the request before applying effects, be idempotent per source/producer ID,
and keep their children in Clank's owned process group rather than daemonizing.
Clank creates and supplies the source's resolved `CLANK_SOURCE_STATE_DIR`, without
reading its private contents. The working directory is the current presentation
host's: the monitor's cwd for shared waits, and the local wait's cwd for fallback
or peek catch-up. An explicit `events read` uses the source-host cwd captured on
the accepted command row (or its saved reply route for older rows). Old rows with
neither context skip the callback with a diagnostic rather than guessing a cwd.

The receipt route is captured from the presenting author's current configuration.
Editing a handler changes later presentations; an in-flight batch keeps its captured
argv/cwd/state directory. Adding a handler also covers an existing source backlog;
removing it disables future receipts without retiring events. Source keys,
subscription arguments and immutable saved reply routes do not change. Omitted
handlers add no receipt callback, WAL reread, runtime coordination or child process.
Invocation-only `--event` receipt handlers are refused; configure the source instead.

Use `clank events read <selector>` (or `--json`) inside the bound agent session to
read an event's full content. `events list` and `events show`, including JSON, expose
only allowlisted routing, identity, lifecycle and reply-operation metadata. They
omit message subjects/bodies, command/timer content, watch instructions and reply
text. Reading verifies the current tool/session/agent binding before output and
after its successful flush; `--author` cannot impersonate a different recipient.
The read records the exact copy's first delivery evidence, then dispatches the same
configured command receipt callback as hooks. It never acknowledges or answers.
A failed write/flush or a replaced binding earns no receipt. Ordinary timeline and
raw filesystem views are not instrumented: this is an explicit delivery boundary,
not proof of model cognition or enforcement against direct filesystem access.

Supported presentations are generic Codex, Claude, OpenCode and agy Stop-hook wakes,
Claude's, Codex's and agy's SessionStart context output, and explicit `events read`.
Native Grok and agy background waits record local delivery evidence but do not dispatch backend
receipt callbacks; arbitrary backend/file reads are outside this version. `events list`, `show`, `ack`,
plain `wait`, and `wait --peek` do not notify. Peek includes pending configured source
rows without starting producers; a SessionStart adapter that emits that result owns
the receipt. Failed/partial output, failed flush, stale bindings, diagnostics, control
messages and source-failure rows never produce a receipt.

Receipts are **best effort**, with no idle polling, persistent dispatch queue,
per-event child or retry worker. Across one wake, receipt work retains at most 256
IDs and 64 KiB of encoded stdin, omitting whole IDs that do not fit. These are receipt
cost budgets; they do not truncate or discard the underlying event or wake. At most
one callback runs at a time per hook, sequentially across sources. A nonblocking
per-source lease skips a busy callback rather than queueing behind it. One monotonic
one-second phase budget covers all routes, including cleanup; the last 200 ms are
reserved for cleanup, and later routes receive no fresh deadline. This bounds
software waiting, not OS syscall latency or uninterruptible kernel activity.

A callback failure never replaces the already emitted wake or its exit result.
Clank isolates callback output, kills/reaps its process group including ordinary
descendants, and retains birth-identity evidence when cleanup is uncertain. Another
callback for that source requires safe recovery, attempted only on a later real
presentation. Crashes, overload and failures can miss receipts, and a later wake can
repeat them. There is no exactly-once or durable at-least-once receipt guarantee,
especially after the event is acknowledged.

Diagnostics are bounded to 4 KiB. Codex/OpenCode use diagnostic stderr; Claude's wake
already occupies stderr, so its latest callback diagnostic replaces
`/tmp/clank-run-<uid>/<repo-tag>.wake-receipt-<author>.diagnostic`. The repo tag is the
first 32 hex characters of BLAKE3 over the canonical repo path bytes. This file is
only diagnostic evidence, never acknowledgement, completion or retry authority.
No existing source is opted in automatically.

Hook adapters report evidence; the monitor owns turn policy. If it cannot answer,
hooks emit a diagnostic and leave pending work intact rather than generating a
model wake. Automatic progress can stop until a monitor is available and a new
hook/wait runs. See [hook ownership](docs/hook-boundary.md) for the full boundary.

## Troubleshooting

`clank doctor` is the first stop — per-section OK / WARN / FAIL with
actionable messages. A healthy bound session looks like (trimmed from
a real run):

```
[repo]
  OK   .clank/.gitignore: up to date at …/.clank/.gitignore
  OK   agent: claude: …/config.json: auto_mode=on (per-agent), session=claude bound to …

[user]
  OK   claude claude: …/.claude/skills/clank-master/SKILL.md: matches embedded content
  OK   claude claude: …/.claude/settings.json: claude Stop hook installed
  OK   claude claude: …/.claude/settings.json PostCompact: claude PostCompact hook installed
  OK   claude claude: …/.claude/settings.json SubagentStop: claude SubagentStop hook installed
  OK   claude claude: …/.claude/settings.json SubagentStart: claude SubagentStart hook installed
  OK   codex codex: …/.codex/hooks.json: codex Stop hook installed

[session]
  OK   env: running inside claude (session …)
  OK   identity: resolved to `claude` via session binding (last bound …)
  OK   role: inferred role: master
```

`WARN … is an old setup version` after an upgrade: run `clank setup` (no
`--force` needed). `WARN … drifted from embedded content` means the file
was edited locally; `clank setup --force` overwrites it.

An agent pane that says **`<label>` is already running in zellij
session `…`, tab `…`** found another live pane named for the same
agent in the repo's workspace. Close that pane or use it there; a
session has one holder, and a second resume of it is what the tool
itself refuses. An agent with no session yet is refused the same way
(**already has a live pane in this repo's tab**), so a fresh agent is
not started twice. A claude agent whose
tab was closed keeps running as a background session; `clank agent
start` notices and `claude attach`es to it instead of resuming, so the
conversation carries on where it was.

**`clank open` could not determine whether a tab/session exists:** the lookup
failed; that does not prove the tab is absent or the server is dead. The error
names the selected session, query argv, exit/timeout and bounded stderr. Check
the failing shell's Zellij session/socket access against the terminal where you
see the tab. Clank does not create tabs after an unanswered lookup. Session/tab
lookups run during the explicit open operation, with a three-second limit each;
inside-session `open --all` shares one tab query. `--print` previews a layout
without querying the server (outside Zellij it previews a fresh session).

**`clank open` says sessions did not answer:** before opening, it checks every
Zellij session on the machine for the repo, and a session that did not answer in
time may hold it, so nothing was opened. Retry, or close the unresponsive
session.

`clank fork create` may open the fork automatically inside Zellij before a later
explicit `clank open --fork …`. If automatic opening fails, the error states the
fork's existing path; the fork remains created. A later query failure likewise
does not undo a tab created by an earlier invocation. Inspect the selected
session before retrying or deleting anything.

**An OpenCode or agy agent in a fork refuses to start, saying its fork may
exist:** clank records each fork request (OpenCode's `session.fork`, agy's
`session/fork`) before sending it and the child's id as soon as the reply names
it, so a start never forks twice. When the reply was lost, the child may exist
without clank knowing it, and starts refuse rather than copy the history again.
Find the child with `opencode session list` in the source repo, or `agy
conversations list`, then, in the fork, run `clank fork recover <agent> --child
<id>`: the next start binds it, moving an OpenCode child into the fork and
confirming it there first.
Or delete any stray child and run `clank fork recover <agent> --forget`, and
the next start forks afresh. Either refuses an agent that is already bound or
already has a recorded child, and touches no other agent.

**A forked agent fails every start the same way:** a fork whose preparation
failed leaves the agent unbound with its fork pending, and each start retries
it. In `clank tui`, the agent's page offers **clear session** while the agent
is bound or has a pending fork; it discards both, after a confirm that names
what it discards, so the next start is fresh. It refuses if either changed
after the confirm showed it. Discarding a pending OpenCode or agy fork does
not delete a child session the tool may already have made; the confirm says so.

**Building takes minutes and `cargo test` seems to hang before any
test runs** — on macOS, that is Gatekeeper. `syspolicyd` assesses
every freshly built executable on its first launch, and a big test
binary on a busy machine is a minute of it, at zero CPU in the
process itself. Add your terminal to System Settings → Privacy &
Security → **Developer Tools** (for Terminal.app:
`sudo spctl developer-mode enable-terminal`); everything it spawns is
then exempt, and a fresh binary starts in milliseconds.

The grant follows the *responsible process*, and a zellij server is
re-parented to launchd — so panes inside zellij are not covered by a
grant to the terminal alone. Add `/opt/homebrew/bin/zellij` (⌘⇧G in
the file picker) as well, then restart the sessions; `clank open`
recreates one.

**`target/` grows by gigabytes a day** — on macOS, rustc's default
unpacked debuginfo kept every object file each build wrote, under a new
name, and cargo never removes them. The repo's `.cargo/config.toml`
packs debuginfo into one `.dSYM` per binary instead, so rebuilding the
same code no longer adds to `target/`. A `RUSTFLAGS` environment
variable replaces that setting, so add `-Csplit-debuginfo=packed` to it.
What cargo still keeps, and the pinned toolchain cannot collect, is one
set of artifacts per distinct build configuration: each `RUSTFLAGS`,
feature set or profile you have built with (about 3 GB for the lib
tests). A `target/` from before this setting still holds the old
objects; run `cargo clean` once, when nothing is building into it.

## Licence

Clank is licensed under [0BSD](LICENSE). The binary includes third-party
web assets and Rust crates under their own licences:
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) covers the assets, and
[crates/cli/notices/rust-dependencies.txt](crates/cli/notices/rust-dependencies.txt)
gives every crate's licence text. `clank licenses` prints all of it.
`scripts/notices/generate.sh` regenerates the crate list after a
dependency change; CI fails until it does.
