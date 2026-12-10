# agy-first-live-fixes
# agy fixes from the first live agent

## Problem

The first live agy agent (`ag`, agy 1.5.27 / LS cli-1.5.25, in this repo)
reviewed clank's agy support from inside its own session and reported
these defects. Each is a claim from that agent, not yet verified: confirm
each against agy's own docs/tool schema (or a live probe) before changing
code, and drop any that does not hold, saying why in the commit.

1. **The skill teaches an out-of-range `run_command` argument.**
   `background_run(Tool::Agy)` (`crates/cli/src/cli/setup.rs`, ~line 215)
   emits ``via `run_command` with `WaitMsBeforeAsync: 0` ``. agy's
   `run_command` declares `WaitMsBeforeAsync` as 500–10000 ("set to 500 for
   commands intended to run in the background") and has `IsDaemon: true`
   for long-running processes. Teach the in-range value.
2. **`agy_launch::trust` misses other spellings of `--settings`.**
   `crates/cli/src/cli/agy_launch.rs` matches only the exact arg
   `--settings`. Go's `flag` package also accepts `--settings=…`,
   `-settings` and `-settings=…`, so a profile using one of those gets a
   second `--settings` appended. Recognise every spelling Go accepts.
3. **No-op hook exits print nothing.** agy's hooks contract says a hook
   must print its result as a JSON object on stdout; empty output is
   logged and fails open. `Route::Ignore`, a silent Stop and a no-work
   SessionStart (`crates/cli/src/cli/agy_hook.rs`,
   `crates/core/src/harness.rs`) print nothing. Print `{}` for agy's no-op
   paths, only for agy (other harnesses have their own contracts).
4. **The shared skill text is wrong for agy.**
   `setup_assets/skill_shared_core.md` says `/clear` (agy: `/new`) and that
   a turn silent 45m while owing work is nudged, which never happens for
   agy (`resume::candidate(Tool::Agy)` is `None`). Make the text true per
   tool, through whatever per-tool substitution the skill renderer already
   uses (as `background_run` does), not a separate agy copy. Derive the
   nudge wording from `resume::candidate(tool)` rather than naming agy, so
   every tool without a resume (grok too) reads true; confirm each tool's
   fresh-session command.
5. **The forced-continuation cap is unprobed.** agy's hooks doc lists
   `terminationReason: "MAX_FORCED_INVOCATIONS"`. Clank wakes agy by
   answering Stop with `{"decision":"continue"}`, so consecutive wakes
   stay in one turn; only 4 in a row were probed. If agy caps them, the
   capped Stop arrives with that reason, `harness/agy.rs` routes it to
   `Kind::Other` → `Route::Ignore`, and the agent is left unparked and
   silent, never nudged.
   - Probe it with a scratch agy session whose hook lives in a scratch
     workspace's `.agents/hooks.json` (as the fixtures in
     `crates/core/tests/fixtures/agy/manifest.json` were recorded); never
     touch `~/.gemini/config/hooks.json`. Answer two questions separately:
     (a) does a run of consecutive Stop continuations hit a cap, and at
     what count; (b) if a capped Stop fires, does agy honour
     `{"decision":"continue","reason":…}` from it, i.e. does the reason
     reach the model and the loop re-enter? Record the terminal outcome
     as a fixture and in `docs/harness-support.toml`, labelled with the
     agy/LS versions. If ~100 continuations reach no cap, record exactly
     that, not "unlimited".
   - Park on a capped Stop only if (b) is proven yes. If agy ignores
     continue there, keep routing it away from the wait so clank never
     records a delivery the model did not get, document the cap and the
     limitation in `docs/harness-support.toml` and the README, and leave
     any recovery mechanism to a follow-up plan.
6. **agy's sandbox blocks `~/.clank`.** In agy's default sandbox,
   `clank status` from inside the agent failed with `reading
   ~/.clank/config.json: Operation not permitted`. Repo-local commands
   worked. Document in the README's agy section what fails under the
   sandbox (global library, cross-repo `clank send --repo`) and how to
   allow it. Do not make clank read around it.

## Out of scope

An agy transcript reader, the ConversationService API, plugin packaging,
`ANTIGRAVITY_APP_DATA_DIR`: separate plans.

## Acceptance

- Each of 1–4 is fixed, or dropped with evidence that it does not hold.
- The continuation cap is measured and recorded. A capped Stop parks
  only if agy was shown to honour continue from it (tested against the
  recorded fixture); otherwise it is not parked and the limitation is
  documented.
- README states the sandbox limitation.
- Tests for each touched module pass, then `cargo test -p clank --lib`
  with the session identity env vars cleared, and any source gate
  guarding the files changed.
