# clank-errors-survive-the-tunnel
# clank's own error answers survive the tunnel

## Why

LLFourn (18 Dec): every send from the phone to quantum's `discussion` (agy) showed a Cloudflare
502 page. Diagnosis so far:

- A scratch native quick tunnel (cloudflare-quick-tunnel 0.3.1) carried POSTs fine: back-to-back,
  after 35 s idle, and with the origin answering after 1/3/8/20 s. The connector is not dropping
  sends.
- An origin that answers **502 text/plain** with its own body reaches the client as `502` with the
  body replaced by Cloudflare's (`error code: 502`; browsers get the HTML "Bad gateway" page). So
  Cloudflare masks any origin 502, and clank's reason is lost.
- clank answers 502 for its own failures: `repo_session.rs` maps every `say`/`stop` error to
  `plain(502, "{error:#}")` (pane admission refused, a pane write that failed, a stale build's
  `upgrade::writing()` refusal…), and `crates/web/src/service.rs` `unknown_outcome()` is a JSON 502.
  Through a tunnel every one of these arrives as Cloudflare's page, so neither the person nor the
  page's classifier (chat-send-failure) can see clank's actual reason — which is why the cause of
  these sends failing could not be read back.

## Change

- clank never answers its own failures with a status a proxy rewrites. Pick status codes Cloudflare
  passes through with the body intact (verify against a live quick tunnel in an ignored test, as the
  scratch probe did: e.g. 409/422/424/500/503; establish which of 5xx Cloudflare masks — at least
  502 — and avoid them), and keep the body clank's JSON (`why`, and `code: outcome_unknown` where
  the outcome is unknown).
- Split the say/stop error: nothing typed (admission refused, stale build refusal before any write,
  lock not taken) is a definite refusal with clank's why; a failure after any byte reached the pane
  is `outcome_unknown` with clank's why. Use the existing `PaneWrite::{NotStarted, Unknown}`
  distinction; don't infer from message text.
- The page (after chat-send-failure) then shows clank's own reason; a proxy's page still reads as
  delivery unknown.
- Keep the 502 → unknown reading in the page for responses clank did not author.

## Tests

- Unit: each say/stop failure class maps to its status and JSON body; the stale-build refusal is a
  refusal; a write that failed after starting is outcome_unknown.
- An ignored live test (needs the internet) proving the chosen statuses keep their JSON body through
  a native quick tunnel, and that 502 does not.
- The page's browser checks: a 409 JSON refusal and the new unknown status render clank's why.
