# release-clank-v0-4-0
# Release clank v0.4.0

## Why

LLFourn: "Can we make a new release for 0.4.0". v0.3.0 is the newest tag. Six plans have landed on
origin/master since then:

- `an-opencode-agent-binds-a-session-opencode-has`
- `clank-finds-a-claude-transcript-in-any-directory`
- `a-user-command-needs-no-key`
- `an-idle-master-raises-no-block`
- `an-attended-wait-leads-with-its-time`
- `a-failing-command-source-keeps-retrying`

CHANGELOG.md's `[Unreleased]` section is empty. At least one change breaks compatibility:
`clank user-command` no longer takes signed envelopes, and its `trust-key`/`keys` commands and the
`ring` dependency are gone, so a site still sending signed requests is refused. That justifies a
minor version.

## Committable preparation (one commit)

- **Versions.** Set every workspace crate and inter-crate dependency to 0.4.0. Update the lockfile
  without unrelated dependency upgrades.
- **Changelog.** Turn `[Unreleased]` into `[0.4.0]` with today's date, and leave an empty
  `[Unreleased]` above it. Write the release notes from `git log v0.3.0..HEAD` and the matching
  `.clank/finished/` plans, grouped as 0.3.0's are: Breaking, Added, Changed, Fixed, Upgrading.
  Describe user-visible behaviour, not internals. Check every Breaking entry against the code as it
  stands now. In particular, check whether the monitor protocol constant changed since v0.3.0; say
  so only if it did.
- **Upgrading section.** Cover:
  - the user-command request shape, and that sites sending signed requests must move to the plain
    `{repo, agent, session, id, command}` request;
  - running `clank setup` to install the new OpenCode plugin and skills;
  - that monitors, TUIs and live agents keep running the old build until restarted (say which of
    these need a restart, from the code);
  - any agent rebind the changes need. Determine this from the code; don't assume.
- **Checklist and pins.** Update RELEASE-CHECKLIST.md for v0.4.0, and keep its unclaimed
  verification items unclaimed. Change any version pins in the README and the book
  (`book/install.sh`) that name 0.3.0.
- **Validation.**
  - Run formatting and strict Clippy.
  - Run the release, installer, licence, reference and harness-support tests.
  - Run `scripts/release-check.sh v0.4.0` against a locally built binary, plus the maintenance
    tests.
  - Check that the dependency notices (the `ring` removal) and the generated CLI reference are fresh.

Publishing and remote builds come after this review. They are not a reason to withhold FINISHED from
preparation that is complete and correct.

## Authorized release operations after finalization

The user's request authorizes pushing, merging and tagging. No further approval is needed.

- Push master to a release branch and open a PR to master. Wait for CI to pass on it, then land it
  with `gh pr merge --rebase`, never a merge commit. Move local master onto origin/master.
- Wait for CI to pass on that exact origin/master commit. Then create and push the annotated
  `v0.4.0` tag once, at that commit. Never move a published tag.
- Follow the Release workflow to completion. Verify the four archives, `SHA256SUMS` and the release
  notes. Run the installer against a temporary destination without touching the installed binaries,
  and report the release URL.
- Reinstall the local clank from the tagged commit (standing approval). Restarting anything is not
  covered.
