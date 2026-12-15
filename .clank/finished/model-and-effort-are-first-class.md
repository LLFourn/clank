# model-and-effort-are-first-class

Reported by the agy master in ~/docs/quantum (2026-12-16):
- Pinning a model or effort means knowing each harness's raw flags (`-m … -c
  model_reasoning_effort=…` for codex, `--model … --effort …` for claude/agy) after `--`.
- With `model = "gpt-6.3-astra"` in ~/.codex/config.toml, a bare-launched codex agent
  started on gpt-6-astra (verify the cause before acting on it: profile CODEX_HOME, codex
  precedence, or a resumed session keeping its model).
- Neither `clank status` nor `clank agent list` shows an agent's configured or running
  model; the master found it only by grepping ~/.codex/sessions JSONL, and, unable to tell the
  model had already been switched interactively, killed a live session that had done work.

## Deliverable

- `--model` and `--effort` on `clank agent add`, `clank agent config` and `clank team agent
  add`, stored as typed launch fields and mapped per tool to that tool's flags (only where a
  tool has them; refuse clearly otherwise). Cite each tool's flag in docs/harness-support.toml.
- `clank agent list` and `clank status` (and the TUI agent row) show the pinned model/effort,
  and, where the tool's session record says, the model the live session is actually on;
  a difference is visible.
