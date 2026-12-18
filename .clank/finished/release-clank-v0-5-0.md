# release-clank-v0-5-0
# Release clank v0.5.0

## Why

LLFourn: "ok can you make a new clank release". v0.4.0 (2026-12-02) is the newest tag. Plans landed
on origin/master since then, from `git log v0.4.0..origin/master`:

agent-clone, agent-row-opens-the-agent, antigravity-agent-tool, agy-can-be-nudged,
agy-clone-forks-its-conversation, agy-first-live-fixes, agy-keeps-its-wait, agy-turns-clank-can-read,
agy-wakes-from-a-background-wait, attend-a-foreign-repo, close-and-rebind-a-team,
compressed-codex-rollouts-are-sessions, feedback-author-from-the-session,
hand-off-waits-honour-attendance, model-and-effort-are-first-class, one-wait-per-hand-off-session,
opencode-fork-under-any-profile, opencode-keeps-its-plugin-loaded, remote-keychain-hang,
spawn-a-clean-room-team, the-web-remote-reads-agy-transcripts,
a-callbacks-exit-outranks-its-broken-pipe — plus untagged test/CI fixes.

CHANGELOG.md's `[Unreleased]` covers only a few of these. The monitor wire protocol moved (to 31),
so a monitor and its clients must be upgraded together, and a new harness (agy) is supported: a
minor version.

## Committable preparation (one commit)

- **Versions.** Every workspace crate and inter-crate dependency to 0.5.0; lockfile updated with no
  unrelated dependency upgrades.
- **Changelog.** `[Unreleased]` → `[0.5.0]` with today's date and an empty `[Unreleased]` above.
  Complete the notes from the git log and the matching `.clank/finished/` plans, grouped as 0.4.0's:
  Breaking, Added, Changed, Fixed, Upgrading. User-visible behaviour, not internals. Verify every
  Breaking/Upgrading claim against the code as it stands (the wire protocol value; whether any
  durable state — agent config, roster, inbox, spawn/fork records — changed shape or needs a
  rebind; that the remote token moved off the macOS keychain).
- **Upgrading section.** `clank setup` (agy hook, skills, plugins); that monitors, TUIs and live
  agents run the old build until restarted and which must restart together (from the code); any
  rebind needed (determine it; don't assume); the macOS remote-token sign-out already noted.
- **Checklist and pins.** RELEASE-CHECKLIST.md retargeted to v0.5.0, keeping unclaimed verification
  items unclaimed (agy joins the harnesses with no clean-account walk recorded); README and
  `book/install.sh` pins that name 0.4.0.
- **Validation.** Formatting, strict Clippy; the release, installer, licence, reference and
  harness-support tests; `scripts/release-check.sh v0.5.0` against a locally built binary plus the
  maintenance tests; dependency notices and the generated CLI reference fresh.

Publishing and remote builds come after review; they are no reason to withhold FINISHED from
complete, correct preparation.

## Authorized release operations after finalization

The user's request authorizes pushing, merging and tagging; no further approval is needed.

- Push to a release branch, open a PR to master, land it on CI pass with `gh pr merge --rebase`
  (never a merge commit), and move local master onto origin/master.
- Require CI passing on that exact origin/master commit, then create and push the annotated
  `v0.5.0` tag once at it. Never move a published tag.
- Follow the Release workflow to completion; verify the four archives, `SHA256SUMS` and the
  notes; run the installer against a temporary destination without touching installed binaries;
  report the release URL.
- Do NOT reinstall the local clank or restart anything: the user asked to hold installs; ask them.
