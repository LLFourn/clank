# until-current-test-is-deterministic
# until_current's test is deterministic

`upgrade::tests::until_current_returns_when_its_build_is_back`
(crates/cli/src/upgrade.rs ~1482) failed on CI for PR #76, which touched
only page.html and browser JS: `tried once, then waited`, left 2 vs
right 1. The test counts replacement attempts inside a 1500 ms timeout
window. Something during that window counted as "the installation
changed", and a second try followed. A late filesystem event from
`installed.replace(1)` is the likeliest cause, but that is unconfirmed.

Find what caused the second try. If it was a stale event from the
test's own setup, that is a fixture-ordering bug: settle the
installation before arming. If production would also re-try on such an
event, that is a real bug: a replacement that failed is tried again with
nothing changed. Replace the timeout window with a deterministic
condition. Never "fix" it by widening the window. Mutation-check.
Targeted: `cargo test -p clank --lib upgrade`.
