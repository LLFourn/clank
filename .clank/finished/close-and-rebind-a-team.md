# close-and-rebind-a-team

Reported by the agy master in ~/docs/quantum (2026-12-16):
- Teardown: no `clank close --repo <dir> [--rm]`. Shutting a throwaway team meant grepping
  `ps` for each repo's agents, `clank tui` and monitor, `kill`, then `rm -rf`.
- Re-attach: to reopen a closed codex team the master recreated the repo, found the thread id
  in ~/.codex/sessions, and bound it with
  `env -u ANTIGRAVITY_CONVERSATION_ID CODEX_THREAD_ID=<uuid> clank as codex --repo …`,
  unsetting its own agy session variable so `clank as` would not bind the caller's session.

## Deliverable

- `clank close --repo <dir> [--rm]`: stops that repo's agents, TUI/zellij session and monitor
  through the process ownership clank already records (never by matching `ps` text), and with
  `--rm` deletes the repo only after everything it owns is gone and only if it is a repo clank
  created or the person confirms. Check what `clank open`'s teardown and zellij ownership
  already offer first.
- `clank agent bind <label> --session <id> [--tool T] [--repo dir]`: binds a named session
  explicitly, never reading the caller's own session env; validates the session exists in the
  tool's store (session_probe::store_home). Look at `clank as` to share its binding path.
