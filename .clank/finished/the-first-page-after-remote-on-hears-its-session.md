# the-first-page-after-remote-on-hears-its-session
# The first page after `remote on` hears its session

## The complaint

Every time the user turns a remote on and opens it, the page stays on
"Waiting for this session…" and never moves on. Reloading it fixes it.
The user has reported this twice, the second time with a screenshot. The
text comes from `paintEmpty()` in crates/web/assets/page.html:974 while
`heard` is false. That means the page has had no `status` frame. Its
socket may or may not be open: the header would say `connecting…` or
`waiting…`. Only the first open after a start is affected, so the cause
is something about the moment the host and its repo-side connector come
up. The page is not the cause.

## What it turned out to be

None of the candidates below. On an uncached first visit `pageshow`
fires after `/events` has opened; `resync()` closed that socket and
waited for its `onclose` to reconnect, and through a quick tunnel that
close never completes. The page now detaches the old socket and
connects at once (`reconnect()` in page.html).

## What is known (from reading the code, not from a reproduction)

- The browser feed is `service.rs` around :585. It subscribes with
  `Session::subscribe_with_snapshot` and replays `view.snapshot`. That
  replay is empty if the connector has not published yet. It then waits
  on `events`.
- The host handles the connector in bridge.rs around :700. A
  `Wire::Snapshot` sets `ready` and bumps `revision`, then broadcasts
  `SessionEvent::Snapshot`.
- `apply_event` (bridge.rs:111) drops any event whose
  `revision <= view.revision`, and calls any jump of more than one a
  gap. On a gap the feed resubscribes.
- A reload works, so the snapshot does reach the host. The bug is in how
  the FIRST browser connection gets from "no snapshot" to "snapshot".

Causes to tell apart, and none of them is ruled out:
1. A revision or generation interaction around the first connect, such
   as a `Disconnected` event or a second connector generation, makes the
   first browser's view drop or skip the Snapshot without resubscribing.
2. The repo side's first snapshot has no `status` frame in its replay,
   and status comes only on a later change. So a quiet session never
   sends one to a page that connected early. A reload then gets the
   retained image, which by then holds status from some later tick.
3. Something in the tunnel or origin path: the first websocket through
   a fresh quick tunnel (`origin.rs` repaired head), or the edge holding
   frames on the first connection.
4. The page opens before the repo-side connector attaches and the feed
   ends. For example, `RecvError::Closed` or a session handle swapped
   under it, so the page sits connected-looking with a dead feed. The
   page's `onclose` retries only if the socket actually closes.

## Approach

Reproduce first, in a self-launched scratch store and tunnel only. Never
touch the user's live remotes, TUIs or tunnels. Start a remote on
loopback, open `/events` with a websocket client right away (before the
connector's first publish if possible), and record which frames arrive.
Do the same through a quick tunnel to settle cause 3. Then fix the cause
that is found, at its source. A page-side "reload if nothing arrives in
N seconds" is not a fix (see memory: fix the loop, don't display it).

## Acceptance

- A test drives the real first-connect order: a browser subscribes to a
  session before its connector publishes, then the connector publishes.
  The test asserts the browser receives a `status` frame without
  resubscribing. Mutation-check it by putting the faulty ordering or
  handling back; a mutant that doesn't compile proves nothing.
- If cause 2 is found: the repo side's first snapshot always carries
  status, and a test fails if it does not.
- The reproduction recipe, and which cause it confirmed, are recorded in
  the commit message.
- Targeted tests only (`cargo test -p clank-web`, the relevant
  `-p clank --lib` modules, browser checks if page.html changes). Never
  run anything workspace-wide, and never spawn the clank binary in
  tests.

## Out of scope

Quick-tunnel creation failures (Cloudflare code 10000).
