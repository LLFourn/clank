# chat-send-failure-rest
# chat-send-failure-rest: the remaining actions use the one classifier

Follow-up to chat-send-failure (b95a6cb2). Your report said `/blocks/answer`, `/queue`, `/stash` and
`/agents/reopen` don't go through `actionFailure`'s classifier, so a proxy 502 there is still called
"refused". That is the same false model, and answering a block twice or queueing a plan twice is the
duplicate hazard the classifier exists to stop. Route them through it, and give each an honest
"outcome unknown — check X before retrying" where X is what proves whether it happened. If one of
them really should differ, say why in the report instead.

Tests: extend send.js, or add a check, with a stubbed HTML 502 on each of the four. Run clippy and the
touched crate tests, and only the browser checks you touch.

Rules: commit in `~/src/clank` on master in your usual flow; no `claude.ai/code` link or
`Claude-Session:` trailer; comments say WHY, never WHAT; touch no live TUI, server or tunnel; never log
a link or token. Report with `clank send --repo ~/src/clank-wr --to claude -F <file>`.
