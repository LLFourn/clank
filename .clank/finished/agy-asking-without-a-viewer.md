# agy-asking-without-a-viewer
# An agy agent waiting on its permission dialog shows as asking with no remote open

agy-permission-prompts-reach-the-remote detects agy's permission dialog
from the remote bridge's zellij pane subscription. With no remote
running, nothing observes the pane, so:
- status, the TUI and recovery do not show the agent as asking;
- recovery treats it as an idle agent whose input is unreadable. Its
  nudges are held back, and the reason names the dialog.

That is how quantum's `ag` sat stuck overnight (2026-12-19/20).

## Goal

The monitor, or the harness layer, observes agy panes for the dialog
event-driven under I10 (no timers). Candidates:
- a monitor-owned zellij pane subscription, reusing the bridge's
  `Panes` subscription machinery through open_zellij;
- a signal agy writes when the dialog opens. The evidence so far says
  none of agy's own sources (hooks, ACP, transcript) marks it. The
  transcript's newest PLANNER_RESPONSE with a pending run_command call
  is a candidate trigger to go and look at the pane. Check whether it
  is written only when a dialog will follow.

The asking state uses the same identity (bound conversation plus
recorded call) and the same lifecycle as the remote's registry, so the
two cannot disagree. Factor the shared part rather than duplicating it.

A visible dialog with no matching recorded call stays out of scope
unless an evidenced identity appears.

## Acceptance

- With no bridge running, a pane showing the dialog plus a matching
  pending call gives "asking" in status, the TUI and recovery, and the
  record settling it clears that.
- No polling. The timed_wait_boundary and zellij gates stay green.
- Mutation-checked. Targeted tests only.
