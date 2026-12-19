# installation-hearing-test-ignores-fixture-closes
# The installation-hearing test is not fooled by its fixture's late close

`upgrade::tests::only_a_change_at_the_installation_is_heard`
(crates/cli/src/upgrade.rs ~1017) asserts `installs_heard()` is
unchanged after a permit drop, using a real watcher. It has the same
hazard that made until_current's test flaky on CI (fixed in
until-current-test-is-deterministic): a sibling test forking while the
fixture's `clank.new` is open hands the child the descriptor, and
inotify reports IN_CLOSE_WRITE when the child closes it on exec, which
can come after the watch is armed. That counts as heard. The window is
narrower than the old 1500 ms, but it is the same race.

Make the fixture's writes unable to produce a late close-write inside
the asserted window. Options: write the fixture before any watch with
no inheritable descriptor outstanding (e.g. write via a path that closes
before rename under a lock shared with the test binary's forks), or
assert through the hearing seam where the test is about counting rather
than native delivery. Keep at least one real-watcher test of what
counts as heard. No production change unless a production bug is found.
Prove stability (repeated runs under parallel load) and mutation-check.
Targeted: `cargo test -p clank --lib upgrade`.
