# one-block-answer-keeps-the-others-drafts
# One block answer keeps the other blocks' drafts

On the remote page, when one block's answer succeeds, the strip's submit
handler sets `stripDrawn = null` and calls `paintStrip()`, which rebuilds
every block form through innerHTML (crates/web/assets/page.html, the
`stripEl` submit listener). A half-typed answer in any OTHER block is
wiped. Found while implementing the-upgrade-notice-can-be-dismissed.

Reconcile the block forms by identity (name + occurrence): add new
forms, remove answered ones, leave the rest's DOM (and its typed text,
focus and in-flight state) alone. Browser check in upgrade.js or a new
blocks.js: two blocks, type in B, answer A, assert B's node and text
survive. Mutation: put back the full rebuild.
