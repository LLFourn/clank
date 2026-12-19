# agy-1-6-input-is-readable
# clank reads agy 1.6's input again, so remote prompts and nudges reach it

## The complaint

The user typed a prompt for quantum's agy master (`ag`) through the
remote page and got:

    Not sent: its input reads as unreadable, not as a prompt that takes
    ordinary text; nothing was…

Overnight, recovery nudges to the same agent were refused at the last
look, and status said "its recovery transport never answered". (The
wording was fixed in a-held-back-nudge-says-why; the refusal was not.)
So clank cannot type anything into an agy pane: remote input, recovery
nudges, and anything else that goes through `composer()`.

## Likely cause (to verify first)

`crates/cli/src/cli/composer.rs` reads agy's input from a
`dump-screen --ansi` capture, pinned to agy 1.5.30's drawing
(docs/harness-support.toml ~395, fixtures in
crates/cli/tests/fixtures/agy_screens/):
- the input is the row between two `─` rules;
- the live glyph `>` is drawn in fg 94 (`AGY_GLYPH`);
- the placeholder `Auto mode: …` is drawn in fg 90 (`AGY_FAINT`).

The installed agy is now 1.6.1 (~/.local/bin/agy, updated 2026-12-19
14:52). The likely explanation is that 1.6 changed one of these, so
`composer(Tool::Agy, …)` returns `Unreadable` on every screen.

Verify before fixing. One observation is not a conclusion: name the other
causes and rule them out. Candidates:
- agy 1.6.1 draws differently;
- the pane is in a state clank should not type into (dialog, menu);
- the zellij capture changed.

## Approach

1. Capture agy 1.6.1 screens the same way the 1.5.30 fixtures were
   taken: a throwaway detached zellij session, a scratch workspace and
   conversation, read with `dump-screen --ansi`, at the pane widths
   clank uses. Never touch the user's sessions or ~/docs/quantum.
   Capture at least:
   - idle with an empty input, with and without the placeholder;
   - a draft;
   - bash mode;
   - the slash menu;
   - a running turn (footer);
   - a line queued behind a running turn.

   Send no prompt that needs the model unless a running-turn capture
   needs one. If so, use the cheapest model, keep it to one short turn,
   and put no user identity in any request.
2. Make `composer` and `turn_running` read 1.6.1 correctly and keep
   reading 1.5.30 (both fixture sets pass). If 1.6 is incompatible in a
   way one reader cannot span, say so and recommend instead.
3. Record the observation in docs/harness-support.toml for agy, with the
   version, the conditions and the evidence, in the existing style.
4. A harness update silently breaking the reader is the deeper failure.
   Find what in clank (doctor, setup, or the harness-support floor and
   ceiling checks) should have said that agy 1.6.1 is unverified.
   Report what exists; propose, don't build, anything larger.

## Acceptance

- New 1.6.1 fixtures, with tests:
  - an empty idle input reads `Empty`;
  - a draft reads `Draft`;
  - `!` reads `Shell`;
  - the slash menu and history read `Unreadable`, not `Empty`;
  - the running and queued footers are detected.
- The 1.5.30 fixture tests still pass.
- Mutation-check each new reading: revert the change and the 1.6.1 test
  fails.
- Targeted: `cargo test -p clank --lib cli::composer`, plus the modules
  of every file touched. No test spawns the clank binary or a real agy.

## Findings (2026-12-20)

### The hypothesis is disproved for the captured states

agy 1.6.1 draws its input as 1.5.30 did. The 22 captures in
crates/cli/tests/fixtures/agy_screens/1.6.1/ (conditions in its
CONDITIONS file), at 50 and 120 columns, all read correctly with the
unchanged reader:
- the input sits between two `─` rules;
- the live `>` is drawn in fg 94 and the `Auto mode: …` placeholder in
  fg 90;
- echoed prompts and the bash-mode `!` are bold 34;
- the footers are the same;
- three things are new in 1.6.1, and all read correctly: a
  background-task panel under the lower rule, the `/model` picker, and a
  launch notice above the upper rule.

That covers the states captured, not every state 1.6.1 can draw. Not
captured: permission or approval dialogs, error banners, very narrow or
very short panes, and screens during long streaming output.

Also, the update could not have caused the reported refusal. Every live
agy agent the user had still ran the process launched before
~/.local/bin/agy was replaced (2026-12-19 14:52). The version each one's
own log records:
- quantum `ag`, pid 10084: 1.5.30;
- quantum `discussion`: 1.5.30;
- p52fun `ag`: 1.5.30;
- ecdlp-l12-audit: 1.5.31.

### The quantum refusal is unresolved

The remote's "its input reads as unreadable" for quantum's `ag` has
another cause. It was not observed: no dump of that live pane was taken.
`admit_write` (crates/cli/src/cli/pane_input.rs ~195) reports
`Unreadable` for each of these, and the message does not say which:
1. a screen state the fixtures do not cover (a dialog, a menu, or a
   screen drawn while constantly busy; ag's log showed model calls every
   ~10 s at the time);
2. `open_zellij::dump_pane_screen` returning `None`: its 3 s budget
   elapsed, zellij exited non-zero, or the output was not UTF-8;
3. `cells()` failing to parse an escape in the dump (the whole screen
   then reads `Unreadable`);
4. the wrong pane targeted.

Follow-ups:
- a-persons-remote-input-always-submits (queued) stops an unreadable
  screen from blocking a person's input;
- a refusal that names which of 1–4 it hit would have diagnosed this at
  once, and is proposed below.

### What warns about an unverified agy version today

- **Source floor and setup.** docs/harness-support.toml gives agy
  `source_floor version = "none"` ("no version check"). Setup's
  `--version` probes cover Claude only (crates/cli/src/cli/setup.rs
  ~898, ~2088). Neither inspects agy.
- **`clank doctor`, "harness fixtures"** (crates/cli/src/cli/doctor.rs,
  `fixture_drift`):
  - What it checks: it runs the installed `agy --version` (the executable
    on PATH, not a running session) and warns for every hook-payload
    fixture in crates/core/tests/fixtures/agy/manifest.json recorded
    under another version.
  - Where it is seen: only in `clank doctor` output (or `--json`). Setup,
    status and the TUI never show it.
  - Why it cannot tell verified from unverified: the agy manifest mixes
    1.5.25, 1.5.27, 1.5.29 and 1.5.30, so it warns on every installed
    version.
  - Screen fixtures: it does not cover them. Nothing checks that the
    composer reader was verified against the running agy.
  - In this incident it would have reported 1.6.1, while every live agent
    ran 1.5.30 or 1.5.31.
- A version ceiling alone would not catch a drawing change. It flags a
  newer version, not a changed screen. The reader's conservative
  `Unreadable` is what actually catches one, and today it does so
  silently.

Proposed, not built:
1. A manifest for agy_screens (and Claude's and Codex's screen fixtures)
   naming the versions the reader was verified on, which doctor
   compares.
2. Record each agent's running harness version at launch (its
   `--version`, or agy's log line) and compare that, not the installed
   binary. Show a mismatch in status for that agent.
3. Make `Composer::Unreadable` carry why (no dump, the dump timed out,
   an escape it could not parse, no glyph, no upper rule, no lower rule,
   faint text that is not a placeholder), and show it in every refusal.
   Of the three, this one turns the next incident into a one-line
   diagnosis.
