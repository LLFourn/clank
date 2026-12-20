# Browser checks for `crates/web/assets/page.html`

The page is JavaScript, and `cargo test` cannot run it: a renamed field
or a clipped element is not an error there, just a blank space. These
checks drive the real `page.html` in a real browser against synthetic
status frames, and they are run BY HAND — wiring them into `cargo test`
would put node and a chromium download between the repo and its tests.

```sh
cd crates/cli/tests/browser
npm install playwright
npx playwright install chromium     # or set CLANK_CHROMIUM to a build you have
node check.js
node bridge.js
node colors.js
node questions.js
node agy_questions.js
node messages.js
node send.js
node actions.js
node upgrade.js
node blocks.js
node scroll.js
node terminal.js
node resume.js
```

`check.js` covers the header, the picker and the draft; `bridge.js` covers multi-megabyte frames, full retained transcript display,
connection notices, recovery on the same socket, and a page that reconnects
without its closed socket ever reporting closed. Its synthetic browser
check complements `large_harness_turns_reach_a_browser_and_survive_connector_outages`,
which drives the real harness parser, Feed, RepoSession, bridge and browser socket.
`look.js`
covers the rendered transcript — markdown, tool grouping, the measure
and the two grounds.

`colors.js` checks actual computed colours across repository state changes at
320/390/768/1280px: links, controls, focused composer, question cards and
historical verdicts stay stable while activity/gate dots change. It also checks
text/button contrast, readable gate labels and draft retention. Set
`CLANK_COLOR_PREVIEW=/tmp/clank-colors` to save screenshots per width.

`questions.js` checks native-only question cards, choice/free-text/private forms,
opaque native IDs, replay/focus/draft preservation, rejection and unknown sends,
cancellation before HTTP replies, duplicate submission suppression, session
changes and private draft storage. Native socket delivery/arbitration has separate
Rust fixtures; this browser test does not claim a live authenticated round trip.

`send.js` checks how a failed send is classified and shown: only clank's
JSON `why` is "Not sent" and gives the draft back; a proxy's HTML 502,
malformed or unrecognised JSON, or an unreadable body is "Delivery unknown"
and re-queues nothing; transcript proof outranks a late error; and at 390px
the clamped status and failure reason never overlap the input or the
transcript text.

`actions.js` drives the block answer, queue add, stash restore and pane
reopen handlers with a proxy's HTML 502, clank's JSON refusal, clank's JSON
`outcome_unknown` (block answers and reopen), a request that never got an
answer and a successful answer whose body was lost: only the refusal reads as
one, clank's unknown shows clank's why, each unknown names what to check
before retrying, the
form keeps its input and exactly one request goes.

`upgrade.js` checks what the page says when a newer clank is installed
under its TUI: kept up for the remote, Chat and Stop stay usable and the
notice names what else waits for a restart and what a restart costs;
refusing everything, Send and Stop are withdrawn and a keyboard submit
sends nothing; a status frame that does not say is warned about rather
than trusted; the notice stays off the composer at 390px; and its ×
puts it away until its reach changes or it goes and comes back, across a
reload and without storage, leaving typed and in-flight block answers in
place and refused actions refused.

`blocks.js` checks that a block's form belongs to its ask: through another
block's answer and through status frames that add, drop or reword blocks, a
form still pending keeps its node, draft, focus and in-flight answer while
its question and the correction stay current; a re-ask under the same name
gets a fresh form, and the old ask's answer landing late leaves it alone.

`scroll.js` checks that the transcript moves only when its reader asks: turns
that arrived while a view was hidden open at the bottom; a follower stays at
the bottom through an image loading after the paint, a smaller viewport, a
growing composer and content shrinking; a reader stays on the turn they are on
(within 1px of its on-screen offset) through appends, a status and pane
refresh, eviction above, a run re-keyed under them, the turn itself vanishing
and a trip to Terminal and back; wheel, keyboard, touch and scrollbar each
leave following and return to it; and a new bound session starts at the
bottom. It launches chromium with scrollbars shown so one can be dragged.

`terminal.js` checks the terminal view on a phone (390px, touch, the
vendored xterm itself rather than the stub): a finger on the xterm pans a
pane larger than the screen both ways; reaching the top, or the button,
reads zellij's scrollback once, which draws above the live screen without
moving it, reaches its oldest line, keeps a line wider than the pane, and
says when it was read, that older or later output is missing, that the read
failed, or that zellij held nothing; a reply for a pane the agent has left
is dropped, and a new pane drops the old one's history and opens at its
bottom even mid-scroll; a reader keeps their place through repaints, a
status line growing, history replaced or shrunk under them, history that
grows after xterm has written it and a pane shrinking; and a follower
stays at the bottom through history arriving or growing late, a taller
pane and repaints. The page turns Chromium's scroll anchoring off for the
terminal (and the check asserts it), so these hold the page's own
placement to account rather than the browser's; that removes a dependency
Chromium demonstrated, not proof of any other browser's behaviour.

`resume.js` checks a phone put to sleep and woken (phone size, touch). Chromium
never really hides a page, so it fakes the visibility and page-transition
events and, between them and inside one task, does what a sleeping phone may
do: lay the page out wider and back, or restore a scroll position, so the
clamp's scroll event arrives only after waking and no size change is
observed. A follower wakes at the bottom and a reader on their turn (or, in
the terminal, with the live screen where they left it) through either, with
only one pair of events, with a turn painted while asleep, with the
reconnect's snapshot of new turns landing before or after the first paint,
and with sizes that changed and came back while it painted asleep; and a
swipe after waking still leaves following. This reproduces in Chromium the
mechanism the fix addresses; it does not prove which one iOS Safari hits.

`messages.js` checks the real page's event timeline against synthetic custody
rows: the mail badge, an external reply's sent marker and destination, escaped
text, and absence of an invented recipient acknowledgement. Rust custody tests
cover actual accepted-operation projection and same-repo inbox merging.

Every check is written so that reverting the fix it guards makes it
fail; they were built by reproducing three defects found in review
(a draft delivered to the wrong agent after an automatic move, auto
not re-resolving after a send, and a clock clipped with the sentence
beside it) and one found here (a browser refusing site data killed the
page on its first statement).

Three things learned from mutating these, all worth keeping in mind
when adding more. A scripted mutation must assert its anchor is
UNIQUE, not merely present — the same line appeared in `applyTurns`
and `applyTurn`, so a mutation aimed at one silently hit the other and
read as "not caught". And: a crash is a failed check (an assertion that cannot
RUN has still told you something, so the run reports it rather than
exiting quietly), and a transparent element is not a dark one — a
colour check that ignores alpha passes for the unpainted element it
exists to catch.

What `cargo test` covers instead — the ids the script asks for, the
fields it reads, the session substitution — lives in `cli::web::tests`
and `cli::status_tui::tests`.
