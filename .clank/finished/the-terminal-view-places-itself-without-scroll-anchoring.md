# the-terminal-view-places-itself-without-scroll-anchoring
# The terminal view places itself without the browser's scroll anchoring

Found while fixing a-reopened-page-is-still-at-the-bottom: giving
`.view.terminal` `overflow-anchor: none` (as `.view.transcript` already
has) fails 5 terminal.js checks, e.g. history arriving under a follower
and history replaced under a reader. So the terminal's placement
(`paneMoved`/`placePane` in crates/web/assets/page.html) currently leans
on Chromium's scroll anchoring. Safari/WebKit has historically lacked
`overflow-anchor`, so on an iPhone the terminal view may jump when
history arrives or is replaced, in ways terminal.js cannot see.

Make the terminal's own placement hold the reader's place by itself:
terminal.js must pass with `overflow-anchor: none` on the terminal
scroller (the test should set it, standing in for a browser without
anchoring), and the transcript's rule stays as it is. Mutation-check
against the current body. Targeted tests only.
