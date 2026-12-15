# compressed-codex-rollouts-are-sessions

Codex compresses old rollouts to `.jsonl.zst` (observed 2026-12-16: quantum's `codex` agent
is bound to a July session whose rollout now has that suffix). `session_probe`'s
resumability check, and the model-record reader from `model-and-effort-are-first-class`,
match only `.jsonl`, so such a session reads as gone: fork/clone classification starts it
fresh (`FreshStale`), the fork launch's re-probe drops it, and `clank agent bind` refuses it.

## Deliverable

Find out from codex itself (its `--help`, `codex resume` on a compressed id in a scratch
CODEX_HOME, or its source) whether `codex resume <id>` resumes a compressed rollout. If it
does, the store probe counts `.jsonl.zst` as present, and the record reader either reads it
(zstd) or reports the model as unknown with that reason. Record the claim in
docs/harness-support.toml. Fixture the compressed name.
