# clanks-tests-do-not-fill-the-disk
# clank's tests do not fill the disk

## The complaint

Running clank's cargo tests fills the user's disk. On 2026-12-19,
`cargo clean` removed 1,248,185 files totalling 1.6 TiB from
/Users/llfourn/src/clank/target. Free space had dropped to 13 GB. The
same thing happened on 2026-10-22 (960 GB, disk full). Each round of
targeted tests during the day cost about 5 GB. The user wants to know
why and wants it fixed.

## What is known

- `[profile.release]` is the only profile configured (lto thin, cgu 1).
  dev/test use defaults: full debuginfo, incremental on.
- There is no `.cargo/config.toml`. Several agents, mutation runs and
  worktree installs (`CARGO_TARGET_DIR=<repo>/target cargo install
  --path <worktree>`) share one target dir.
- Mutation-heavy work rebuilds the lib test binary many times.
- Cargo never garbage-collects target/. Every distinct fingerprint
  leaves its own hashed `deps/<crate>-<hash>` artifacts and its own
  `incremental/<crate>-<hash>/s-*` session dirs.
- Some tests may invoke cargo or build binaries themselves:
  crates/cli/build.rs, and it/ modules that mention cargo
  (opencode_plugin_lifecycle, codex_question_protocol, grok_*,
  pages_workflow, ci_workflow). Unverified.

## Approach

Measure before fixing. target/ is empty now.
1. Run one representative cycle and measure target/ by subdirectory
   (`du` on deps/, incremental/, build/, debug/, any nested target dirs
   tests create) after each step:
   - `cargo test -p clank --lib <module>`;
   - a source touch + rebuild;
   - `--test it <module>::`;
   - a feature or env change that forks fingerprints (e.g. a different
     RUSTFLAGS or CARGO_TARGET_DIR use);
   - one install from a worktree.
2. Find what grows per cycle and why. Candidates:
   - debuginfo size;
   - incremental session accumulation;
   - fingerprint forks: env vars read by build.rs (`rerun-if-env-changed`),
     differing features or RUSTFLAGS between agents/CI/install,
     `cargo install` from a different path sharing the dir;
   - tests that build into their own target dirs or copy binaries.
3. Fix the causes in the repo's config, not in the user's habits.
   Likely parts, each justified by the measurements:
   - a dev/test profile with `debug = "line-tables-only"` (or
     `split-debuginfo` on macOS);
   - removing a build.rs env dependency that forks fingerprints;
   - making tests that build reuse the shared target;
   - documenting or automating a bounded cleanup if cargo genuinely
     cannot avoid growth. Cargo's own target GC is unstable, so state
     what is possible on the pinned toolchain.

   Keep CI and release behaviour unchanged unless a measurement says
   otherwise.

## Acceptance

- The commit message records the per-step growth before and after the
  fix, and the identified causes.
- Repeated test cycles (e.g. 10 source-touch rebuilds of
  `-p clank --lib <module>`) grow target/ by a bounded, measured amount,
  not linearly by GBs.
- Debugging still works for what developers use (panics with line
  numbers; backtraces).
- Targeted tests only. Never run the full workspace test suite. No test
  spawns the clank binary. Keep watching `df` while measuring.

## Evidence (measured 2026-12-19)

Setup: rustc/cargo 1.99.1, aarch64-apple-darwin, dev/test profile,
scratch `CARGO_TARGET_DIR` on a copy of a271e718, session identity vars
unset. Lib command `cargo test -p clank --lib cli::open_zellij` (129
passed every step); it command `cargo test -p clank --test it
git_boundary::` (2 passed every step). Sizes are allocated `du -sk` in
GiB, retained after each completed build; peak sampled every 3 s never
exceeded the previous retained total by more than 0.09. "touch" bumps
lib.rs's mtime, "edit" changes a comment, "span-shifting edit" inserts
a line. The install is `cargo install --path crates/cli --locked --root
<scratchpad>/install-root --force` from a second checkout; its +1.20
is `target/release/`, which the next install overwrites.

Before (default macOS `split-debuginfo=unpacked`, full debuginfo):

| step | deps | incremental | build | total | .rcgu.o |
|---|---|---|---|---|---|
| lib cold | 3.98 | 2.94 | 0.08 | 5.65 | 2559 |
| lib touch 1 | 3.98 | 4.29 | 0.08 | 7.01 | 3071 |
| lib touch 2–5 | 3.98 | 4.21 | 0.08 | 6.93 | +512 each → 5119 |
| lib edit 1–5 | 3.99–4.00 | 4.25 | 0.08 | 6.96–6.97 | +512 each → 7679 |
| it cold | 4.56 | 4.49 | 0.08 | 7.87 | 8511 |
| it edit 1, 2 | 4.56 | 4.63 | 0.08 | 8.01 | 9343, 10175 |
| lib with a different RUSTFLAGS | 8.54 | 6.17 | 0.16 | 12.27 | 12734 |
| lib back to default flags | 9.75 | 6.24 | 0.16 | 13.54 | 13246 |
| lib from second checkout path | 10.95 | 6.24 | 0.16 | 14.79 | 13758 |
| install from second checkout | 10.95 | 6.24 | 0.16 | 15.99 | 13758 |
| lib span-shifting edit 1 | 12.16 | 6.25 | 0.16 | 17.20 | 14270 |
| lib span-shifting edit 2 | 12.73 | 5.55 | 0.16 | 17.71 | 14782 |
| lib span-shifting edit 3 | 13.29 | 5.51 | 0.16 | 18.23 | 15294 |

After (packed on macOS, `debug = "limited"`):

| step | deps | incremental | build | total | .rcgu.o |
|---|---|---|---|---|---|
| lib cold | 2.32 | 2.34 | 0.08 | 4.69 | 0 |
| lib touch 1 | 2.32 | 3.67 | 0.08 | 6.03 | 0 |
| lib touch 2–5 | 2.32 | 3.58 | 0.08 | 5.95 | 0 |
| lib edit 1–5 | 2.32 | 3.62 | 0.08 | 5.98 | 0 |
| it cold | 3.59 | 3.75 | 0.08 | 7.61 | 0 |
| it edit 1, 2 | 3.61 | 3.89 | 0.08 | 7.76 | 0 |
| lib with a different RUSTFLAGS | 6.37 | 4.86 | 0.16 | 10.80 | 2559 (env replaces config) |
| lib back to default flags | 6.37 | 4.94 | 0.16 | 10.88 | 2559 |
| lib, RUSTFLAGS incl. packed | 8.68 | 4.91 | 0.23 | 13.94 | 2559 |
| lib back to default flags | 8.68 | 4.91 | 0.23 | 13.94 | 2559 |
| lib from second checkout path | 8.68 | 4.93 | 0.23 | 14.00 | 2559 |
| install from second checkout | 8.68 | 4.93 | 0.23 | 15.19 | 2559 |
| lib span-shifting edit 1 | 8.68 | 4.11 | 0.23 | 14.38 | 2559 |
| lib span-shifting edit 2, 3 | 8.68 | 4.03 | 0.23 | 14.29 | 2559 |

The 2559 objects after the fix are the deliberate plain-RUSTFLAGS fork
and never grow again. Four alternations between the two checkouts after
the fix retained +0.00 each. The live shared target, a few hours after
the 2026-12-19 clean, held 10,583 leftover `.rcgu.o` (4.7 GB; 12 lib
builds × 256 codegen units plus 7 lib-test builds × 256).

Ruled out by the same runs: incremental sessions (bounded at one extra
per unit, the one-off +1.3 on touch 1 in both runs), checkout-path
hash forks (a second checkout reuses artifact names, it only forces a
recompile), release installs (no debuginfo, overwritten in place),
`build/` (~0.1–0.2) and `.fingerprint` (~8 MB). So no build.rs env
dependency or test-owned target dir needed changing; neither grew.

Debugging, with packed + limited on macOS: a probe panic `v[3]` on an
empty slice under `RUST_BACKTRACE=1` printed
`panicked at crates/cli/src/cli/open_zellij.rs:7262:9` and frames
`clank::cli::open_zellij::measure_probe::deep at
./src/cli/open_zellij.rs:7262:9`, with std frames resolved to
`panicking.rs:679`. `line-tables-only` was as fast but dropped module
paths from frame names, so `limited` was kept.

Link time: packed with full debuginfo added 10–20 s of dsymutil per
test link (lib touch 20 → 35 s, it edit 9.7 → 27 s); `limited` brings
those to 25 s and 13 s.

Not measured: Linux. `[profile.dev] debug = "limited"` cannot be
target-conditional in Cargo.toml, so Linux CI test builds also get
limited debuginfo. That is an intentional tradeoff: limited keeps line
tables and function names, which is all CI uses (panic locations and
backtraces); CI never attaches a debugger, and smaller debuginfo only
shrinks its cache. Linux has no unpacked-objects leak (split-debuginfo
defaults to off there), so the packed flag stays macOS-only.
