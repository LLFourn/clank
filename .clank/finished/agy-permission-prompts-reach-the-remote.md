# agy-permission-prompts-reach-the-remote
# An agy permission prompt shows on the remote and can be answered there

## The complaint

2026-12-20: quantum's agy master (`ag`) stopped on its own permission
dialog. The user saw it only in the zellij pane:

    Reason: The command sends a message to `discussion`, …
    Requesting permission for:
      clank send --to discussion -m "Honest post-mortem …"
      … (18 lines hidden)
    Run this command?
    > 1. Yes, run command
      2. Yes, and always allow in this conversation for …
      3. Yes, and always allow for commands that start wi…
      4. No, cancel
    ↑/↓ Navigate · tab Amend · ctrl+g edit/expand comma…

The user: "Clank remote doesn't recognise questions from ag so I have
no way to answer this."

This is very likely what made the composer read `Unreadable` for this
agent earlier the same day: the remote refused the user's prompt, and
recovery nudges were held back. Confirm that from the dialog's drawing,
captured in a throwaway session, against `composer()`.

## Goal

When an agy agent is waiting on a permission prompt (or any agy
multiple-choice prompt), the remote shows it as a question with its
options, and the person answers it from the page. The page must not
fall back to a free-text box that types into a dialog.
- Find what agy records for such a prompt:
  - its transcript, log, or SQLite store;
  - hook payloads (is there a permission or notification hook?);
  - the ACP server (`agy acp`), which may expose permission requests;
  - the screen as a last resort.

  Prefer a structured, owned source over screen-scraping, as the Claude
  question path does (web/native_questions.rs: "Transcript call IDs
  never authorize answers"). If only the screen shows it, say so and
  design the answer path with the same care as the shell-exit work:
  - recognise the dialog positively from captured evidence (agy 1.5.30
    and 1.6.1);
  - answer with evidenced keys (a digit, or arrows and Enter);
  - confirm the dialog went away.
- Status, the TUI and the agent's state show "asking" for this agent, so
  recovery treats it as a question pending for a person, not as an idle
  agent with an unreadable input.
## clank's own commands are allowed by default (user, 2026-12-20)

The user: "why can't ag just send clank send commands by default. That
should be a default global allow."

`clank setup` already installs a global allow for Codex
(`prefix_rule(pattern=["clank"], decision="allow")`, setup.rs ~1702).
It does nothing for agy.

The user's ~/.gemini/antigravity-cli/settings.json already holds
`"permissions": {"allow": ["command(clank)"]}`, and agy 1.5.30 still
asked about `clank send --to discussion -m "<multi-line text>"` in Auto
mode. Find out why, from evidence captured in a throwaway workspace and
conversation:
- the rule may match only the bare command `clank`, so agy needs a
  prefix or wildcard form (find the form agy accepts; its log names
  invalid rules);
- the multi-line or quoted argument may defeat the match;
- Auto mode may ignore allow rules, or apply its own judgement first;
- the running process may have started before the rule existed.

Then make it the default:
- `clank setup` installs the evidenced agy allow rule for every `clank`
  command into agy's global settings. Do it idempotently, preserving
  the user's other settings, in the same style as the Codex rule; doctor
  checks it.
- If agy needs it per launch instead (`--settings`), pass it there.
- If no rule can stop the prompt in Auto mode, say so with the evidence
  and recommend the launch mode that honours it.

Record the result in docs/harness-support.toml.

## Answer contract (from intro review)

- **Ownership.** The question shown and the answer sent are tied to:
  the bound session; the live owner and its pane; the request's
  identity or generation, as the chosen source gives it.
  - Re-check all three right before delivery.
  - None of these may redirect or replay an answer: a rebinding, the
    prompt answered locally, a replacement question, a duplicate click,
    or someone typing in the pane at the same time.
  - Follow the existing owned-request model:
    native_questions::Window/Request and claude_questions validate an
    owned request, not a dialog that merely looks like one.
  - If screen evidence cannot establish that the prompt is still the
    same one, show the prompt but refuse remote answering, and say why.
- **Delivery outcome.**
  - An unconfirmed delivery is Unknown. It is never a reason to retry.
  - The dialog disappearing does not by itself count as acceptance.
    Claim acceptance only from evidence (the command running, or agy's
    record).
- **What the person sees before approving.**
  - The complete requested operation, and each option's actual
    permission scope, taken from an evidenced source (agy's record, ACP,
    hook payload, or the expanded dialog if expanding it is evidenced
    and side-effect free).
  - If only truncated text is available (`… (18 lines hidden)`, cut-off
    "always allow" options), show it marked incomplete. Remote approval
    is then unavailable, and the page says why.
  - Never turn truncated terminal text into what looks like a complete
    approval card.
- **Architecture.**
  - Detection and lifecycle live in the harness and monitor layers.
    Keep hooks minimal.
  - The asking state is bound to the session and cleared when the
    prompt is resolved or the session is rebound.
  - Observation is event-driven (I10).
  - Prompt families supported from captured evidence stay distinct from
    unrecognised multiple-choice screens, which are shown as unanswerable.

## Acceptance additions (from intro review)

- Regression cases for these transitions:
  - the session rebound between showing and answering;
  - the prompt answered locally first;
  - a replacement question with the same text;
  - a duplicate click;
  - concurrent local typing;
  - an unconfirmed delivery reported as Unknown and not replayed.
- Long and multi-line commands, and truncated options, at both widths:
  either the full content comes from an evidenced source, or the
  question is marked incomplete and refused for remote approval.
- The default allow rule:
  - If evidence shows a supported allow rule suppresses the prompt,
    the no-prompt check applies.
  - If evidence shows no allow rule suppresses it in Auto mode, the
    branch is satisfied by documenting that, with evidence, and by the
    recommended supported launch mode.
  - The rule must stay scoped to clank, keep unrelated settings, and
    never override an explicit user restriction.

## Acceptance

- Captured agy permission dialogs (1.5.30 if obtainable, and 1.6.1), at
  50 and 120 columns, with tests:
  - the dialog is recognised with its options;
  - the composer reads it as not-a-prompt;
  - the answer keys select the chosen option and the dialog clears.
- A remote-page test (crates/cli/tests/browser or the web unit tests)
  shows the question with its options and posts an answer.
- Mutation checks on each recogniser guard and on the answer path.
- Where a supported rule exists, a clank command with a multi-line `-m`
  argument runs in a throwaway agy session with no prompt under the rule
  setup installs (otherwise see the Auto-mode branch above); setup and doctor
  tests cover installing the rule idempotently.
- Targeted tests only. No live user session is touched; captures happen
  in throwaway zellij sessions.

## Scope revision (after review of 65a9bbfe)

In scope now:
- The remote reads agy's dialog from the pane subscription it already
  runs, ties it to the call agy recorded, and answers it. Identity is the
  bound conversation and the recorded call; presentation (width, cut
  labels, a moment unreadable) never changes it. Only agy's record of
  the outcome, the record moving on to another call, or a rebind ends a
  question. While the remote runs, the agent's asking state is recorded
  through the monitor (`Control::Questions`) from that same reading.
- A write clank makes into an agy pane whose dialog is open is refused
  and names the dialog: a person's order from the page (also disabled on
  the page) and the automatic writers' (nudges).

Deferred, with why:
- An asking state for an agy agent when no remote is running. The only
  event that a dialog was drawn is a zellij pane update, and today only
  the remote's bridge subscribes to panes; the monitor reads a pane only
  when it is about to write. Producing the state without a viewer means a
  monitor-owned, long-lived pane subscription per agy agent (a new
  producer under I10 and the zellij cost gates), or a timer, which I10
  rules out. That is its own plan: `agy-asking-without-a-viewer`.
- An asking state for a dialog clank cannot tie to a recorded call (no
  record yet, a mismatch, or an unrecognised dialog). It is shown on the
  remote, refused, and not recorded as asking: the state is keyed by the
  call, and a key invented from the screen would be the presentation-
  based identity this revision removes.

Until then, recovery's writes are held by the dialog itself (the composer
reads it as no input, and the refusal says agy's permission dialog waits
for a person), not by an asking state.
