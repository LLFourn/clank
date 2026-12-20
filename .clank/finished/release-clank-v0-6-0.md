# release-clank-v0-6-0
# Release clank v0.6.0

## Why

LLFourn (2026-12-21): "release a new clank". v0.5.0 (2026-12-18) is the newest tag. Plans landed on
origin/master since then, from `git log v0.5.0..origin/master`:

the-remote-renders-latex-math, chat-send-failure, chat-send-failure-rest,
clank-errors-survive-the-tunnel, a-hosting-tui-keeps-its-remote-writable,
a-commits-files-open-in-an-editor, the-first-page-after-remote-on-hears-its-session,
the-remote-transcript-scrolls-only-when-asked, an-agent-start-takes-or-says-why,
the-upgrade-notice-can-be-dismissed, one-block-answer-keeps-the-others-drafts,
until-current-test-is-deterministic, clanks-tests-do-not-fill-the-disk,
installation-hearing-test-ignores-fixture-closes, a-held-back-nudge-says-why,
agy-1-6-input-is-readable, a-persons-remote-input-always-submits, codex-0-179-input-is-readable,
codex-wake-repeat-reads-the-real-record, a-stale-remote-host-keeps-the-page-current,
agy-permission-prompts-reach-the-remote, the-remote-terminal-view-scrolls,
a-reopened-page-is-still-at-the-bottom, agy-asking-without-a-viewer,
the-terminal-view-places-itself-without-scroll-anchoring — plus untagged gate/CI/clippy fixes.

Several user-visible features landed (remote terminal history, agy permission prompts answerable from
the remote, the default agy `command(clank)` allow rule, a commit's files in an editor, LaTeX), so
this is a minor version. If the code shows the bump should differ, say so in review rather than
shipping a wrong number.

## Committable preparation (one commit)

- **Versions.** Every workspace crate and inter-crate dependency to 0.6.0; lockfile updated with no
  unrelated dependency upgrades.
- **Changelog.** `[Unreleased]` → `[0.6.0]` with today's date and an empty `[Unreleased]` above.
  Complete the notes from the git log and the matching `.clank/finished/` plans, grouped as 0.5.0's:
  Breaking, Added, Changed, Fixed, Upgrading. User-visible behaviour, not internals. Verify every
  Breaking/Upgrading claim against the code as it stands: the monitor wire protocol value at v0.5.0
  vs now; the remote control protocol; whether any durable state (agent config, roster, inbox,
  question state, recovery attempts — `Attempt.unsent` was added) changed shape or needs a rebind.
- **Upgrading section.** `clank setup` (now installs agy's `command(clank)` allow rule into
  `~/.gemini/antigravity-cli/settings.json`, and refuses when a deny/ask rule names clank); that
  monitors, TUIs hosting remotes and live agents run the old build until restarted, which must
  restart together (from the code); that a running agy reads its permission rules only at start;
  that Codex 0.169/0.172 agents stay unreadable for nudges (only 0.174+ is read) — state it only if
  the code still says so.
- **Checklist and pins.** RELEASE-CHECKLIST.md retargeted to v0.6.0, keeping unclaimed verification
  items unclaimed (none of the remote phone fixes were tried on a real iPhone; agy dialog observation
  never ran against a real zellij in tests); README and `book/install.sh` pins that name 0.5.0.
- **Validation.** Formatting, strict Clippy; the release, installer, licence, reference and
  harness-support tests; `scripts/release-check.sh v0.6.0` against a locally built binary plus the
  maintenance tests; dependency notices and the generated CLI reference fresh. Targeted tests only,
  never workspace-wide `cargo test`.

Publishing and remote builds come after review; they are no reason to withhold FINISHED from
complete, correct preparation.

## Authorized release operations after finalization

The user's request authorizes pushing, merging and tagging; no further approval is needed.

- Push to a release branch, open a PR to master, land it on CI pass with `gh pr merge --rebase`
  (never a merge commit), and move local master onto origin/master.
- Require CI passing on that exact origin/master commit, then create and push the annotated
  `v0.6.0` tag once at it. Never move a published tag.
- Follow the Release workflow to completion; verify the four archives, `SHA256SUMS` and the notes;
  run the installer against a temporary destination without touching installed binaries; report the
  release URL.
- Reinstall the local clank from the merged sha (standing approval); restarts still need asking.
