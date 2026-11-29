# an-attended-wait-leads-with-its-time
# An attended wait leads with its time in the status TUI

## Why

LLFourn: "for clank attending things can you please put the time/duration at the start of the line in
clank status tui".

Today an attended wait's marker reads `⌛ <subject> · 3m/5m · pid 123`. Subjects are long (a `--desc`
or a subagent's description), so the time sits at a different column on every row and is the first
field cut off when the row narrows to fit. The time is what a person scans the list for: how long
has this been going, and is it past its bound? Put it first, at a fixed column.

## Build

Every TUI surface that draws an attendance puts its age first, right after the glyph:

- the single marker on the agent row (`fit_marker` in `status_tui/render.rs`): `⌛ 3m/5m · <subject> · pid 123`
- the multi-attendance marker (`fit_markers`): each covering segment `⌛ 3m/5m · <subject>`
- the agent detail page's `attending` lines and the wait page's other-waits lines, both from
  `Attended::line` (`agent_state.rs`): `⌛ 3m/5m · <subject> · <rests_on…>`

What stays the same:

- **Narrowing order.** When the row is too narrow, pid drops first, then the age. The subject is
  truncated only after both are gone, and never below `MIN_SUBJECT`. With the age at the front, a
  dropped age leaves the line as `⌛ <subject>`. The rule is still that the subject never drops.
- **Waits with nothing to time.** An attendance with no age, and the `○ <subject> — <why>` lines for
  waits that cover nothing, are unchanged.
- **`clank status` text output.** `Attended::summary` is out of scope; the request is for the TUI.

The age goes first in one place per surface, not by re-sorting the fields after they are built.
Update the doc on `fit_marker`, which names the drop order, so it still says what the code does.

## Tests

- Single marker at full width: the age comes right after `⌛ ` and before the subject. At a width
  that fits only the age and subject, the pid is gone and the age still leads. At a width that fits
  only the subject, it reads `⌛ <subject>`. Existing marker-width tests are updated to the new order.
  None is deleted.
- Multi-attendance marker: each covering segment leads with its age.
- `Attended::line` leads with the age.
- Mutation-check: put back the old field order in `fit_marker`, and the full-width test must fail.

## Done when

It's merged on `master`.
