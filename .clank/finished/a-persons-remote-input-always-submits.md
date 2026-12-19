# a-persons-remote-input-always-submits
# A person's input from the remote always goes in and is submitted

## The complaint

The user typed a prompt to quantum's agy master from the remote page and
got "Not sent: its input reads as unreadable, not as a prompt that takes
ordinary text; nothing was typed". Then "It won't let me do it on the
zellij remote tab either." The user's rule:

> On remote sessions it needs to always strictly submit things. This is
> a user who is ordering it. It has to cut through everything. Nudges
> are a different situation.

## The mechanism

`say_on` (crates/cli/src/cli/pane_input.rs ~904) is the pane path for a
person's words (`say_to_pane_for_tool`, carrying a `RemoteInput`). It
calls `admit_write`, which refuses:
- when `readable(tool)` is false, which refuses every person input to a
  harness clank has no composer reader for;
- when `composer()` reads anything other than `Empty` or `Draft`. For
  quantum's `ag` it read `Unreadable`, for a reason not yet observed.
  agy-1-6-input-is-readable showed it was not the 1.6.1 update: the
  unchanged reader handles every captured 1.6.1 state, and the live
  agents still ran 1.5.30. That plan records the candidate causes.

This plan changes human-input policy. It does not repair a version
regression: whatever makes a screen unreadable, a person's input should
not be held back by it.

That is the right gate for clank's own automatic typing (recovery
nudges), which must never type over a person's draft. It is the wrong
gate for a person's explicit order.

## Goal

A person's input sent through the remote, by any path (the remote page,
or a remote tab/TUI that types for a person), is typed and submitted
whatever clank reads on the screen.
- The screen reading is used only to fix up a state clank positively
  recognises as one that would misroute the text. For example, in shell
  mode, leave shell mode first so the words go in as a prompt, not a
  shell command. Fix it up; never refuse.
- An unreadable screen, or a harness with no reader, is not a reason to
  hold back: type and submit.
- Decide deliberately what happens to an existing `Draft`, and say why
  in the plan's finish message: keep today's behaviour of appending, or
  submit only the person's words. The person's words must be submitted
  either way.
- The only remaining reasons not to submit are a real inability: no
  pane, the pane lock unobtainable, the write failing. Each is reported
  as exactly that.
- Recovery nudges and every other automatic typing keep the strict
  `admit_write` / last-look gate unchanged. Make the two paths distinct
  in the types, so a person path cannot pick up the automatic gate by
  accident and a nudge cannot pick up the person's override. For
  example, the person path requires `RemoteInput` (or a person token)
  and the automatic path never has one.

Find every path where a person's typed words reach a pane: the remote
page, the remote/TUI tab, `clank tui` typing, block or question answers
typed into panes, and anything else under `pane_input`. List them in the
plan's evidence, and apply the rule to each one that carries a person's
explicit order.

## Delivery contract (from intro review)

- **Dispatch, not confirmed acceptance.** On an unreadable screen, or a
  harness with no reader, typing plus Enter cannot prove the prompt was
  accepted: a menu, a dialog or a shell may consume it differently.
  - Success means the write sequence completed. Report it as "sent",
    not "accepted", unless real acceptance evidence exists (e.g. the
    transcript records the prompt).
  - Keep `PaneWrite::Unknown` / indeterminate outcomes after any
    partial write, including after a preparation step such as leaving
    shell mode.
  - Never replay automatically.
  - Add failure-injection tests at each boundary: before preparation,
    between preparation and text, between text and submit.
- **Leaving shell mode.** `Composer::Shell` is positive evidence that the
  words would run as a shell command, not go in as a prompt. Typing them
  there is a different operation, so it is never done.
  - For each harness whose reader recognises Shell, an exit sequence is
    required before dispatch. It must be backed by harness-specific
    evidence captured in a throwaway session (never the user's) and
    recorded in docs/harness-support.toml.
  - A fake Terminal recording keys does not prove those keys leave shell
    mode.
  - If no exit can be established, or it does not complete, report that
    specific inability. The prompt is never run as a command.
  - This is the only screen state that still holds a person's input
    back. An unreadable screen is uncertainty, not evidence, and is
    typed through.
- **"Only remaining reasons" means screen-state admission only.** Keep
  every other protection unchanged: `RemoteInput` authority, pane
  targeting, upgrade and ownership permits, request validation.
- **Raw keys are not prompts.** The remote terminal and TUI paths that
  forward raw keystrokes keep their contract. Do not turn every raw key
  into a submit. The inventory distinguishes:
  - semantic prompt submissions, where this rule applies;
  - raw key forwarding, which is unchanged.

## Acceptance

- Tests through the `Terminal` seam. A person's input on each of these
  screens is typed and submitted:
  - an `Unreadable` screen;
  - a harness with no reader;
  - an agy 1.6-like unrecognised screen;
  - a `Draft`;
  - shell mode, which is left first.
- Recovery's typed send still refuses each of these, with its existing
  tests unchanged.
- Mutation checks:
  - putting the automatic gate back on the person path fails the tests;
  - putting the person path's override on the nudge path fails the
    tests.
- Targeted: `cargo test -p clank --lib cli::pane_input`, plus the module
  of each caller touched. No test spawns the clank binary, a real
  harness, or zellij.

## Inventory

Every path by which words or keys reach an agent's pane, and whether this
plan's rule applies. All pane writes go through `pane_input` (its `Terminal`
trait over `open_zellij::write_pane_action_classified`).

Semantic human orders (the rule applies):

- **The remote page's `/say`.** `repo_session::input` → `Zellij::say` →
  `web::say_with`, which mints the `RemoteInput`, tries Codex's app-server
  when a bound thread takes it, and otherwise types through
  `pane_input::say_to_pane_for_tool` → `say_on`. This is the only route by
  which a person's typed words reach a pane, and the only caller of the
  person path (`Order`). Target checks, the `RemoteInput` authority, the
  pane lock and `Admitted` are unchanged.
- **The remote page's Terminal tab.** Read-only (`disableStdin: true`): its
  words go through the same `/say`. It is the "zellij remote tab" of the
  complaint, so it is covered by the line above, not a second path.

Unchanged, and why:

- **Raw keys: the remote stop.** `/stop` → `pane_input::stop_pane` sends one
  interrupt key (Esc, Ctrl+C for Grok) and no text. It is a key, not a
  prompt, so it is never turned into a submit. Neither the remote page nor
  `clank tui` forwards any other keystroke to an agent's pane.
- **Block and question answers.** A block answer is written to the block
  file (`block::answer_block`); a native question is answered through the
  harness's own channel (Claude's hook broker, Codex's app-server). None
  types into a pane.
- **`clank nudge`, event wakes and recovery's typed sends.** `nudge`,
  `wake_for_events_async` and `submit_async` (custody `may_send_now`,
  recovery) all go through `deliver`, which types only into an input read
  as empty and confirms by the harness's record. They are clank's own
  typing ("nudges are a different situation"); a draft there may be a
  person's, so the strict gate stays. They hold a write `Permit`, never a
  `RemoteInput`, so they cannot reach the person path.
- **User commands.** `type_user_command` types `!<line>` for the monitor's
  dispatcher under its own evidence and empty-input check. It is an
  automatic shell command, not a person's prompt.
- **Codex native sends** (`codex_chat::send`, `codex_interrupt`) go to the
  app-server, not the pane.

## Draft decision

A person's order typed onto a draft is appended to it, as before, and the
whole line is submitted. The draft may be the same person's words, typed in
the terminal or left by an earlier send whose submit key was lost; clearing
it would destroy their text without a trace and would need a clear key
observed for each harness. Appending still submits the person's words. They
are appended with no separator, as before.
