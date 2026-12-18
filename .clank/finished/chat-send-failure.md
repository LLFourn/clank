# chat-send-failure
# chat-send-failure: only clank may say a message was not sent, and the failure stays readable

## What happened (18 Dec, reported by LLFourn through the life assistant)

iPhone Safari on 5G, the `~/docs/quantum` remote over its Cloudflare tunnel, discussion → Chat. A
send failed. The composer showed `Not sent:` followed by Cloudflare's raw error page (`<!DOCTYPE
html>` … `502: Bad gateway`). That text overlapped the chat text, and the conversation became
unreadable.

The underlying 502 is unverified. When the controller checked later, the quantum remote was On and
answered `/login` with 200 both locally and through the tunnel. Its TUI's web server
(`clank-web-cloudflare`) had restarted about 45 minutes earlier, so the send may have hit that window,
or an edge or 5G blip. Do not chase it on the live remote.

## What the controller found (check it, don't take it as given)

`crates/web/assets/page.html`:
- `actionFailure` (≈ line 538) parses the body as JSON. If that fails, it uses **the whole body** as
  the error message, and sets `outcomeUnknown` only for clank's own `code: "outcome_unknown"`.
- The `/say` handler (≈ line 2770) then treats any `!r.ok` without that code as definitely not sent.
  It marks the outbox entry `failed`, gives the text back to the draft, and writes `Not sent:
  ${err.message}` into `#sent`. The transcript also paints `entry.reason` for the failed entry
  (≈ line 1671).
- `.say .sent` (≈ line 324) has `overflow-wrap: anywhere` but no bound on its height or lines.
- Lines 1223, 2247, 2636 and 2344 also throw or show `await r.text()` raw.

## The model this is missing

A response is clank's answer only if clank produced it, which means clank's JSON error shape. Anything
else (a proxy's 502, 504 or 520, an HTML page, an empty body) comes from something between the browser
and clank. It proves nothing about whether clank received the message.

A Cloudflare 502 or 524 can arrive after the origin has already taken the request. Calling it "Not
sent" and handing the text back to the draft invites a duplicate send. That is the same hazard the
existing `uncertain` state ("Delivery unknown — check Chat history before retrying") exists to prevent.

Make that distinction in one place, the response classifier, so every caller gets it:
- **clank refused it** (clank's own JSON, not outcome_unknown): not sent, with clank's `why`.
- **clank's outcome unknown**: clank's `outcome_unknown`, *or any response clank did not author*. The
  reason is one short line built from what is known, e.g. `the tunnel answered 502 Bad Gateway`, and
  never the body. Keep the raw body only in `console.error`.

Route the other raw `r.text()` error paths through the same classifier, unless one has a reason to
differ; say so if it does.

## Layout

- The composer's status line (`#sent`) and a transcript entry's failure reason stay contained at
  phone width. Clamp to a line or two (ellipsis), with the full reason available on tap or in a
  title, and never overlap the input or the transcript.
- The draft stays legible after a failure. Check what happens to a long draft given back beside a
  long reason.

## Tests

- A browser check with a stubbed non-JSON 502 (HTML body, as Cloudflare sends it) on `/say`. It
  shows a short "delivery unknown" reason with no markup, the outbox entry is `uncertain` (not
  `failed`), and the text is not silently re-queued for a duplicate send.
- A clank JSON refusal still says `Not sent: <why>` and gives the draft back, as now.
- At a narrow viewport (iPhone width, WebKit if the harness has it, otherwise Chromium at 390px),
  `#sent`'s and the failed entry's boxes don't intersect the input's or the transcript text's boxes.
  Assert it with geometry, not only a screenshot.
- `cargo clippy` clean and the relevant crate tests per commit. Run only the browser checks you touch
  or add, and name them; never the full browser suite.

## Rules

- Commit in your repo (`~/src/clank`, on master), in your usual flow. Do not push or post anywhere
  beyond what your own workflow already does.
- No `claude.ai/code` link and no `Claude-Session:` trailer in any commit or message.
- Comments explain WHY, never WHAT: delete any comment the code already says, and keep only
  rationale, constraints, hazards and rejected alternatives.
- Do not restart, cycle or touch any live TUI, web server or tunnel, in particular the quantum
  remote. LLFourn's live session and URL must survive.
- Never print, log or commit a login link or token.
- Report to this controller when done with `clank send --repo ~/src/clank-wr --to claude -F <file>`.
