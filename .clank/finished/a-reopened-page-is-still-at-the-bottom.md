# a-reopened-page-is-still-at-the-bottom
# A remote page reopened from the background is where the reader left it

The user (2026-12-20, phone): "There is also a scroll problem after I
close my phone and reopen it and go back to the web app. It is not the
bottom where it should be."

The reader was following the bottom of the transcript when the phone
was closed. Reopened, the page is somewhere above the bottom.

The scroll model from #76 (crates/web/assets/page.html):
- each transcript view holds `{follow, marks, at}`;
- only the reader's own scroll changes `follow`, and a scroll ending
  somewhere other than `at` counts as the reader's;
- a ResizeObserver calls `place()`, and a layout clamp is detected and
  corrected;
- `follow` resets only for a different agent, a new view, or a new
  bound session.

Coming back from the background adds events #76 did not cover:
- `pageshow` / `visibilitychange`, then `resync()`, which reconnects
  (#75 `reconnect()`);
- iOS Safari restoring scroll positions from a frozen page (bfcache),
  or firing scroll events while the page is hidden or resized to zero;
- the viewport height changing while the address bar shows or hides;
- a fresh snapshot and transcript repaint after the reconnect, possibly
  with many new turns.

Candidate causes, each to be ruled in or out:
- a browser-restored or zero-height layout scroll is read as the
  reader's, so `follow` turns off;
- the repaint after reconnect replaces the view, so `follow` resets to
  an anchor;
- `place()` runs before the new content's layout settles;
- the visual viewport shrinking.

Name the one that fires. Then fix it in the model, not with a
scroll-to-bottom on `pageshow`: a reader who had scrolled up must
still be where they were.

Acceptance: browser checks (crates/cli/tests/browser, phone viewport)
that simulate a background and resume:
- `visibilitychange` hidden then visible;
- `pagehide`/`pageshow` with `persisted`;
- a zero-height or resized viewport while hidden;
- new turns arriving on reconnect.

With those events, a reader following the bottom is at the bottom
afterwards, and a reader scrolled up keeps their place. Each check is
mutation-checked against the cause found. The existing scroll.js
checks stay green. Targeted tests only.
