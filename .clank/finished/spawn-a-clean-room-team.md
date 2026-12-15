# spawn-a-clean-room-team

An orchestrating master (the agy master in ~/docs/quantum, 2026-12-16) runs clean-room
research sprints: a throwaway repo per model, seeded only with a PROMPT.md, briefed to
work and reply back with `clank send`. Bootstrapping one costs ~8 commands and scratch files:
mkdir + git init; write and commit PROMPT.md; `clank agent add <label> --tool … --repo <dir>
-- <tool flags>`; commit `.clank/.gitignore` (or the repo starts dirty); write the brief and
`clank send --master --repo <dir> --reply-to <me> --reply-repo <parent> -F <brief>`;
`clank open --repo <dir>`; `clank attend` + a `clank wait --for commit --repo <dir>`.
Three teams ≈ 25 commands. Several steps (agent add, open, attend) first failed inside agy's
terminal sandbox (~/.clank/config.json, /tmp/clank-socks/) and needed unsandboxed retries.

## Deliverable

One command that creates a team repo from seed files and a brief, e.g.
`clank spawn <dir> --tool codex [--model M --effort E] --seed PROMPT.md --brief kickoff.md
[--reply-to <label>]`: it creates the repo with a clean committed `.clank/`, commits the
seeds, rosters a master (from a library agent or `--tool`), queues the brief with the reply
route, opens it, and has the caller follow it (see the `attend-a-foreign-repo` plan, which
it should reuse rather than duplicate, and `model-and-effort-are-first-class` for the
flags). Before designing, check which steps `clank init` / `fork create` already compose,
and decide whether this is a new verb or an extension of an existing one. Also record which
of these commands fail in agy's sandbox and why, and whether any can avoid needing it.
