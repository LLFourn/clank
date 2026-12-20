# the-remote-terminal-view-scrolls
# The remote's terminal view can be scrolled

The user (2026-12-20, on a phone): "I don't seem to be able to scroll
content on the terminal view."

What is known (crates/web/assets/page.html):
- The terminal view is an xterm with `scrollback: 0` and
  `disableStdin: true`, sized to the pane (~line 1172). It sits in
  `.terminal`, which has `touch-action: pan-x pan-y pinch-zoom` (~line
  303). `scrollToBottom()` is called on paint (~line 1288).

Find out which kind of scrolling fails:
- panning a pane larger than the phone viewport, sideways or down;
- reading history above the visible screen, which `scrollback: 0`
  rules out entirely;
- both.

Check in the browser harness (crates/cli/tests/browser, see its README)
at a phone viewport with touch emulation. Then make the view scroll the
way a person on a phone expects:
- the whole pane can be panned;
- the history zellij holds for the pane can be read, if the bridge can
  supply it (zellij dump-screen with full scrollback, through
  open_zellij), within a bounded size;
- a paint does not yank the reader back to the bottom while they are
  reading. Reuse the transcript view's follow/anchor model from
  the-remote-page-scrolls-only-for-its-reader (#76) if it applies.

Acceptance: browser checks at a phone viewport with touch emulation
cover:
- panning a pane larger than the viewport;
- scrolling into history;
- a repaint while scrolled up keeps the reader's place;
- following at the bottom stays at the bottom.

Each check is mutation-checked. Targeted tests only.
