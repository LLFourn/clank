# Release checklist

Current preparation: **v0.6.0**, 2026-12-21. v0.5.0 was published 2026-12-18,
v0.4.0 2026-12-02, v0.3.0 2026-11-19; v0.2.0 (2026-11-12) was the first
published release; 0.1.0 was a development version, not a published tag. Earlier planning details and implementation
evidence remain in `.clank/finished/`.

## Release policy

- Publish prebuilt binaries on GitHub Releases; serve the checksum-verifying
  installer from GitHub Pages at `llfourn.github.io/clank/install.sh`.
- Ship macOS and Linux, arm64 and x86_64, with both `clank` and its sibling
  `clank-web-cloudflare`. Linux uses static musl and requires Linux 5.3 or newer.
- No Windows, crates.io or Homebrew release. The crates.io name belongs to an
  unrelated project; installing this checkout through Cargo remains supported.
- Licence: 0BSD. macOS binaries are unsigned and not notarized; README installation
  guidance explains the Gatekeeper distinction for browser downloads.
- Publish a plain `vMAJOR.MINOR.PATCH` tag once, at the exact reviewed commit whose
  CI passed. Never move a published version tag to repair a failed release.

## Implemented release infrastructure

- [x] **Licence and attribution.** Workspace licence/repository metadata,
  `LICENSE`, `THIRD-PARTY-NOTICES.md` and generated Rust dependency notices ship
  with the binaries. CI checks licences and notice freshness.
- [x] **Linux CI.** Pushes and pull requests run formatting, strict Clippy,
  fixture-based tests, maintenance tests, workflow linting and licence checks.
  Each test run isolates its runtime and clears inherited session identities.
  A separate job checks the release validator from a production-only Cargo cache.
- [x] **Versions and changelog.** Workspace and internal dependencies use 0.6.0.
  `scripts/release-check.sh` requires matching tag, Cargo version, binary version
  and changelog section. The release notes come from `CHANGELOG.md`.
- [x] **Durable configuration and upgrades.** Versioned config boundaries reject
  malformed or unsupported documents instead of silently applying defaults.
  Monitors and other long-lived processes retire on build replacement. Durable
  state changes are breaking, not migrated. v0.6.0 changes no stored shape:
  an agent's start attempt and a recovery attempt's reason are optional
  fields, and 0.5.0's records read as written, so no agent is unbound. The
  monitor protocol stays 31 and the remote control protocol 2. A TUI hosting
  a remote stays on its old build until restarted, and agy reads the
  `command(clank)` rule `clank setup` now installs only when it starts.
  `CHANGELOG.md` says what to do on upgrade.
- [x] **Post-rewrite hooks.** Init and doctor share Git's effective hook location;
  plain hooks can be chained, managed/symlinked hooks are left alone.
- [x] **Security work.** `SECURITY.md` documents the threat model and residual
  risks. The remote token is a private file on every platform; the macOS
  keychain is no longer read, so a former keychain install is signed out once
  rather than prompted. The remote remains opt-in. Same-user processes are
  not a security boundary, and external event text remains untrusted input.
- [x] **Website and reference.** The Pages workflow publishes `book/`, including
  the installer. Generated CLI reference freshness is checked by tests.
- [x] **Release binaries and installer.** The Release workflow builds and
  smoke-tests the four targets natively, checks versions, packages both binaries,
  requires the complete archive set, creates `SHA256SUMS`, and publishes last.
  Installer fixtures cover platform selection, checksums and custom destinations.
- [x] **Runtime exercised during development.** Event-driven local monitoring,
  attended background work, master-following event sources, repo-wide blocks and
  test-fixture cleanup have passed their plan reviews. This is development and
  automated-test evidence, not a substitute for the clean-account walks below.

## Verification not claimed

- [ ] **Clean first run per harness.** The procedure is
  `docs/first-run-walk.md`; results live in `docs/harness-support.toml`.
  No clean-account walk or complete native acceptance set is recorded as passed
  for Claude Code, Codex, Grok, OpenCode or agy (Antigravity CLI). OpenCode and
  agy have no native acceptance test yet; agy's behaviour is recorded from scratch
  probes of agy 1.5.25 to 1.6.1, not a walk. The README therefore says "not yet
  tested" for each harness.
- [ ] **Full macOS CI matrix.** Routine automated CI runs on Linux. macOS is used
  for development and local checks; release runners build and smoke-test the
  executables, rather than running the full suite on all four targets.
- [ ] **macOS signing/notarization.** Not provided for this release.
- [ ] **macOS remote sign-out on upgrade.** Tests use isolated stores; a real
  former keychain install being signed out once, with no keychain prompt, is
  not observed.
- [ ] **Remote fixes on a real iPhone.** Terminal history and scrolling,
  transcript following, placement after the phone wakes, the dismissable
  upgrade notice and the failure display were checked in the browser harness
  (Chromium; WebKit for the first-page reconnect), not on a real iPhone. The
  iOS cause of the wake-from-sleep jump is not proven.
- [ ] **agy dialog observation against a real zellij.** The monitor's and the
  remote's reading of agy's permission dialog is tested on captured agy 1.6.1
  screens and fake pane subscriptions; it never ran against a live zellij in
  tests. Whether a running agy re-reads `settings.json` was not tested.

Ignored live tunnel and installed-harness tests are reported as not run, never
counted as passes. These limitations remain documented in the release notes and
support record; they do not become successful checks merely because a tag exists.

## v0.6.0 publication run

These operations follow review/finalization of the preparation commit. Record
actual results in the release handoff, rather than checking them off in advance.

- [ ] Push the reviewed commit to a release branch and open a pull request to
  master. Once its CI passes, land it with `gh pr merge --rebase`, never a merge
  commit, and move local master onto `origin/master`.
- [ ] Require successful CI for that exact `origin/master` commit before pushing
  `v0.6.0`.
- [ ] Confirm the Release workflow built all four archives and published the
  release with the expected changelog notes and `SHA256SUMS`.
- [ ] Verify asset checksums and exercise the v0.6.0 installer with a temporary
  destination, leaving the developer's installed binaries untouched.
- [ ] Report the GitHub release URL and the observed build/install results.

## Follow-up work

- Record real clean-account harness walks and native acceptance results.
- Add native OpenCode and agy acceptance coverage and, if practical, a scheduled harness
  acceptance job with pinned versions.
- Revisit macOS signing/notarization and additional routine platform CI.
