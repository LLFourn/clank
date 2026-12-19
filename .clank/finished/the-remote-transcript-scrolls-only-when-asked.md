# the-remote-transcript-scrolls-only-when-asked
# The remote transcript scrolls only when its reader asks

## The complaints

1. Opening the remote: once the transcript finally loads it is NOT at
   the bottom; the reader has to scroll down through it.
2. While reading, "something happens" and the view randomly jerks to
   somewhere nearby.

## What the code does now

`paintTranscript()` (crates/web/assets/page.html ~1776–1836) decides
whether to follow the tail by measuring geometry at paint time:
`atBottom = scrollTop + clientHeight >= scrollHeight - 40`, then after
rebuilding sets `scrollTop = scrollHeight` if so. There is no persistent
notion of whether the reader is following the tail or reading.

Likely mechanisms (hypotheses — confirm each before fixing):
- `.view` is `display: none` until shown (CSS ~179). A paint into a
  hidden view measures 0/0/0, "is at bottom", pins a 0 — and the view is
  then shown at scrollTop 0, i.e. the top. That fits complaint 1: the
  first transcript usually arrives before or around `show()`.
- Content grows AFTER the paint: images load, MathML lays out, `details`
  open. The pin happened at the old height, so a follower ends up above
  the bottom, and the next paint measures "not at bottom" and stops
  following altogether.
- While reading: paints remove or rekey nodes above the reader
  (retention evicting old turns, run wrappers re-created, the 60-second
  `setInterval` repaint, outbox entries replaced by recorded turns), with
  no anchor kept, so the content under the reader shifts.

## The model to implement

Each transcript view has an explicit follow state, changed only by the
READER (scroll/wheel/touch input, and `show()` of a view, which starts
following), never inferred from geometry at paint time:
- **following**: the bottom stays pinned through every change in
  content size — paints, image loads, layout of math, the view becoming
  visible. Use a ResizeObserver on the turns box (or equivalent) rather
  than pinning only at the end of a paint.
- **reading**: the turn the reader is looking at stays where it is on
  screen across paints (record an anchor element and its offset before
  mutating, restore after; or make CSS `overflow-anchor` work and prove
  it does), and nothing the page does moves them.
- Scrolling back to the bottom resumes following.
Programmatic scrolls must not be read as the reader leaving the bottom.

## Acceptance

- Browser checks (new file or bridge.js/messages.js) that drive each
  mechanism deterministically, no sleeps:
  - turns arriving before the view is shown → shown at the bottom;
  - an image/tall element growing after the paint → still at the bottom;
  - reader scrolled up, then turns appended, the oldest turn evicted,
    and a run wrapper re-keyed → the anchored turn's on-screen offset
    is unchanged (within 1px);
  - reader scrolls back to bottom → following again.
- Mutation-check each: put back the paint-time `atBottom` measurement;
  drop the resize pin; drop the anchor restore. Each must fail its check
  (a mutant that fails to load proves nothing).
- Record which hypothesised mechanisms were real in the commit message.
- No WHAT comments. Targeted browser checks only; never workspace-wide
  cargo test.
