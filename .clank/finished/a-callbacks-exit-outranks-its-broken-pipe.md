# a-callbacks-exit-outranks-its-broken-pipe
# A callback's exit status outranks the broken pipe its early exit caused

## Problem

`crates/cli/src/cli/owned_callback.rs` `deliver` joins the stdin write, the
stderr read and the exit, then checks them in that order:
`write?; let tail = tail?; exited?;` and only then reads the status. A handler
(reply handler or `receipt_command`) that exits nonzero without reading stdin
makes a request larger than the pipe buffer fail with EPIPE, so the reported
error is "Broken pipe" and the handler's exit status and stderr tail — the
diagnostic the operator needs — are discarded. Acceptance is unaffected (the
event stays unhandled either way); only the diagnosis is lost. This was found
when the failing-receipt test in `turn_custody_tests.rs` had to make its
callback read stdin first to observe its own exit status.

## Change

In `deliver`, once the child has exited, decide by the exit status first:
a nonzero status reports `backend callback exited {status}: {tail}` whatever
the write did. Only a zero exit consults the write and read results: a zero
exit whose request write failed is still a failure (the handler accepted a
request it did not fully receive), reported as such. Keep the reap/kill and
group-cleanup paths unchanged.

## Tests

In owned_callback's own tests (in-process, no clank binary): a callback
`printf 'why' >&2; exit 7` that never reads stdin, given a request well over
the pipe buffer (e.g. 1 MiB), fails with an error naming the exit status 7
and `why`, not a broken pipe. Mutation check: the old check order fails it.
The `turn_custody_tests.rs` callback keeps reading its stdin: its comment's
reason (the 800ms budget) still holds, and this plan does not touch it.

Out of scope: retries, budgets, acceptance semantics.
