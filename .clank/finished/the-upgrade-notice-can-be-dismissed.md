# the-upgrade-notice-can-be-dismissed
# The upgrade notice can be dismissed

## The complaint

The remote page's strip shows "newer clank installed · restart to
upgrade" with a four-line explanation (`upgradeNotice()` /
`paintStrip()` in crates/web/assets/page.html ~1050–1080). On a phone it
takes a big slice of the screen and there is no way to put it away. The
user wants to dismiss it.

## Approach

- A dismiss control (×) on the upgrade notice only. Block forms and the
  correction line are not dismissable: they are work to do, not news.
- Page-only. The notice carries no build identity (`upgrade_payload`
  sends `reach` and the constant `STALE_BADGE`), and another install
  while the TUI is still stale changes nothing the reader can act on.
  So the dismissal is keyed by `reach` alone: a change of reach (e.g.
  `input_only` → `nothing`) shows the notice again, and the dismissal is
  forgotten when the notice goes away (the TUI restarted), so the next
  stale period shows it afresh. No newer-build promise.
- Dismissing hides the notice only: actions it refused still refuse
  with their own message.
- Remember the dismissal per browser in localStorage (wrapped in
  try/catch; the page must work without it) so a reload or reconnect
  doesn't bring it straight back.
- Dismissing must not discard block work: `paintStrip` rebuilds every
  form through innerHTML when its signature changes, so a typed answer
  or an in-flight answer would be lost. Hide the notice without
  rebuilding the forms.
- The dismissal is kept in memory when storage throws.
- The × is a labelled, keyboard-operable button.
- `paintStrip()`'s signature check must include the dismissal, so the
  strip repaints (and hides when nothing else is in it).

## Acceptance

- A browser check in crates/cli/tests/browser/upgrade.js: the notice
  shows, × hides it and the strip hides when it was the only content; a
  reload keeps it hidden; a frame with a different reach shows it again;
  blocks in the strip are unaffected, including an already-typed
  answer and one in flight; the notice going away and coming back shows
  it again; storage that throws still dismisses for the page's life;
  a refused action still refuses after dismissal. Mutation-check by keying the
  dismissal on nothing (always hidden) and on a constant.
- No WHAT comments. Targeted browser checks only.
