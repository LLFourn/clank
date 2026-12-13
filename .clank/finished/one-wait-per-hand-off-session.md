# one-wait-per-hand-off-session

A `clank wait` that runs inside a hand-off harness session (agy, Grok) is
that session's automatic wait, with no flag needed; `--automatic` goes.

## Why

Today a wait decides what kind of wait it is in two places. `automatic()`
(`crates/cli/src/cli/wait.rs`) reads the session from the environment, and
the hidden `--automatic` flag (`WaitArgs::automatic`, `cli/mod.rs`) changes
only what happens when that read comes up empty (`route()`): with the flag
the wait exits quietly (`Route::Quiet`), without it the wait falls back to a
manual one (`Route::Manual`). The flag is a one-bit record of "the Stop hook
asked for this", there to patch up the one disagreement: inside a hand-off
session with auto off, a hook-requested wait must not become a manual wait,
but a person's bare `clank wait` does (documented in
`docs/grok-integration.md` step 4: "automatic while auto is on, manual
otherwise").

That is two sources of truth for one decision. In the cases that occur, the
session in the environment already says who the wait belongs to, so the
model should be:

**A wait that finds a hand-off session in its environment is that session's
automatic wait, and nothing else.**

- Auto on → it waits as today.
- Auto off → it exits at once with one line saying auto mode is off, and
  wakes nothing (`Route::Quiet`, plus the line on stderr). This matches what
  the monitor already does to an automatic wait whose auto mode turns off
  mid-wait (`WaitBinding::ensure_current`, "automatic wait cancelled").
- No hand-off session in the environment → a manual wait, as for a person at
  a terminal.

`--peek`, `--for` and `--die-with-owner` keep their current carve-out from
`automatic()`: they are explicit modes, not the hook's wait.

## Changes

- `automatic()` / `route()` in `wait.rs`: return a three-way answer
  directly: Automatic, Quiet ("session found, auto off") or Manual ("no
  session"), instead of `Option` plus a flag check. The auto-off case becomes
  a named variant, not a `None` the flag reinterprets.
- `WaitArgs::automatic`: keep it parsed, hidden and ignored for one release,
  because live agy and Grok conversations already have "run
  `clank wait --automatic`" in their history and a rejected flag would break
  their next wait. Its doc says exactly that. Do not add a test that the flag
  is gone or ignored; test the kept path.
- `ARM_WAIT` in `crates/core/src/harness/agy.rs` and `grok.rs`: ask for a
  bare `clank wait`. Update the tests that match the text
  (`grok_launch_acceptance.rs`, `grok_hook_tests.rs` asserting
  `args.automatic`; assert the parsed args route Automatic instead).
- Docs: `docs/grok-integration.md` step 4 (drop the bare-vs-flag
  distinction; state the rule above), the README agy paragraph (~line
  1131), and the `setup.rs` skill text (~line 193). Recorded fixtures under
  `crates/core/tests/fixtures/agy/` keep their `--automatic` text: they are
  observed payloads.
- Sweep for the belief, not the spelling: grep `automatic` across `crates/`,
  `docs/` and `README.md` for any other reader that treats the flag as the
  marker of a hook-requested wait. `doctor.rs`'s `grok_report(automatic)` is
  unrelated (a launch-profile property); leave it.

## Behaviour change, accepted

A person who types `clank wait` deliberately inside an agy or Grok session
with auto mode off now gets "auto mode is off" and an exit, not a manual
wait. The skills already tell agents never to run `clank wait` themselves,
and a person can turn auto on or run it outside the session.

## Tests

- `route()` cases: a hand-off session with auto on → Automatic; a hand-off
  session with auto off → Quiet, with or without the legacy flag; no session
  → Manual, with or without the legacy flag; `--peek`/`--for` inside a
  session → Manual.
- Mutation-check: restoring the old `None if args.automatic => Quiet` arm
  must fail the "bare wait, session, auto off → Quiet" case.

Run `cargo test -p clank --lib cli::wait`, `cli::grok_hook`, the agy
harness tests in `clank-core`, then `--test it grok_launch_acceptance::`
(with the session env vars cleared).

## Invariants / provenance

No harness behaviour claim changes: agy and Grok still run the requested
command as a background task with their environment, as already recorded in
`docs/harness-support.toml`. Only the text of the request changes.
