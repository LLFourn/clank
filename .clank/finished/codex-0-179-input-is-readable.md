# codex-0-179-input-is-readable
# clank reads Codex 0.179's input, so nudges and wakes reach Codex panes again

## The finding

While capturing shell-exit evidence for
a-persons-remote-input-always-submits (2026-12-20), we found that Codex
0.179.0 draws its input between two `─` rules, like Claude. It no longer
draws it on the coloured background band that
`composer(Tool::Codex, …)` (crates/cli/src/cli/composer.rs) expects.

So every Codex 0.179 empty or draft input reads `Unreadable`, and all of
clank's automatic typing into a Codex pane is refused:
- recovery typed sends;
- `pane_input::deliver` (nudges and event wakes);
- custody `may_send_now`.

That plan made 0.179's `!` shell line readable between the rules, so a
person's order is never typed into shell mode. It deliberately left the
empty and draft readings `Unreadable`, because 0.179's submit and record
were not checked.

This is the same class as the quantum agy incident: an automatic nudge
held back at the last look and reported, until a-held-back-nudge-says-why,
as the transport never answering.

## Approach

1. Find which Codex versions the user's live Codex agents actually run.
   Read only each process's own version evidence; never touch their
   panes or sessions. A running process may predate an update.
2. In a throwaway detached zellij session only, capture Codex 0.179.0
   screens at 50 and 120 columns:
   - empty idle, with and without a placeholder;
   - single-line and wrapped drafts;
   - `!` shell mode;
   - the slash menu;
   - a running turn and a queued line, if the reader's `turn_running`
     depends on them;
   - history after a turn.

   Redact identity, and record the conditions.
3. Verify what clank's automatic typing relies on for 0.179:
   - the submit key sequence (`codex_submit_argv`, the paste-burst
     window);
   - that the harness's own record shows the prompt as delivered.

   If either changed, fix it with evidence, or keep refusing and say so.
4. Teach the reader 0.179's ruled input, Empty and Draft, while still
   reading the band-drawn versions the existing fixtures cover. Keep
   history, menus and cut screens `Unreadable`.
5. Record the observation in docs/harness-support.toml.

## Acceptance

- 0.179 fixtures with tests for Empty, Draft, Shell, the menu and
  history. The existing Codex fixtures still pass.
- The pre-fix reader fails the changed readings. Mutations of each new
  guard fail their tests.
- A typed recovery send into a 0.179-shaped screen (through the
  `Typist` / `Terminal` fakes) is admitted for Empty and refused for a
  Draft.
- Targeted:
  - `cargo test -p clank --lib cli::composer cli::pane_input`;
  - `cli::recovery` and `cli::monitor` if touched;
  - `--test it harness_support::`.

  No test spawns the clank binary, a real harness, or zellij.

## Findings (2026-12-20, supersede "The finding" above)

- **Layout depends on the terminal background, not on the version.**
  Codex queries the background with OSC 11. Inside zellij 0.46.0 a
  pane's answer arrives about 0.51 s late (measured twice), so Codex
  launched in zellij draws its no-background layout:
  - 0.174.0, 0.177.3 and 0.179.0 draw `─` rules;
  - 0.169.1 and 0.172.0 draw a bare `›` line, which cannot be bounded
    and stays `Unreadable`.

  When the answer is prompt, 0.169.1 and 0.179.0 both draw the band.
  Captures are in crates/cli/tests/fixtures/codex_screens/{0.179.0,older}/.
- **Codex's prompt record was never what clank read.** `prompt_record`
  matched `event_msg`/`user_message`. None of the 423 rollouts on this
  machine (cli 0.149.0–0.179.0) has that event. Every version records
  `event_msg`/`item_completed` with `item.type == "UserMessage"`. So no
  typed Codex send could ever be confirmed, on any layout. Fixed here.
- **0.179 screens that must not be typed into:** the launch recap
  notice, the slash menu, the model picker, and Esc-Esc browsing. All
  are drawn in reverse video and read `Unreadable`. History prompts have
  a dim glyph and read `Unreadable`.
- **Live agents** (from each process's mapped executable and its
  rollout's `cli_version`, read only): most run 0.169.1 or 0.172.0 and
  remain unreadable until restarted on 0.174 or later.
- **Not fixed here (follow-up):** `wake_repeat::codex_boundary`
  (crates/cli/src/cli/wake_repeat.rs ~166) still matches
  `user_message`/`agent_message`, which the rollouts do not contain, so
  only task events move its boundary.
