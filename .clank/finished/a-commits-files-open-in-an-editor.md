# a-commits-files-open-in-an-editor
# A commit's files can be selected and opened in a floating editor

## Why

LLFourn (18 Dec), with a screenshot of the TUI's commit page: the DOCUMENT section lists the
commit's files with their `+N -M` counts (`status_tui/mod.rs` ≈2317 builds it from
`git_io::commit_numstat_at`; `render.rs` draws it, `input.rs` ≈912 holds the page cursor), and `↑↓`
only scrolls. "Make it possible to scroll-select, and if you press enter on one have it open in a
zellij floating pane in whatever their default editor is (if not set, use some good platform-
specific guess, and make sure markdown at least goes to something that will render it)."

## Change

- **Selection.** On a commit page, `↑↓` moves a highlighted row through the file list (the list
  scrolls to keep it visible); the summary line is not selectable. Keep scrolling the rest of the
  document reachable (e.g. selection moves within the file list and scrolls past its ends into the
  prose, or PgUp/PgDn keep scrolling) — choose and say. The key hint in the rule names `⏎ open`.
- **What opens.** The file as it is now in the repo's working tree (the person wants to edit or
  read it). A file the commit touched that no longer exists in the worktree (deleted or renamed
  since) opens as the commit's version, written read-only to a temp file under the repo's runtime
  dir and named for its path and the short sha, so nothing pretends it is the live file. Paths are
  resolved inside the repo; never follow one outside it.
- **Where.** A zellij floating pane in the repo's session, titled with the file name, closing when
  the program exits. All zellij calls through `open_zellij` (the ownership and cost gates apply).
  Outside zellij (the TUI run in a plain terminal), say so in the status line rather than taking
  over the TUI's terminal.
- **Which program.**
  - Markdown (`.md`, `.markdown`): something that renders it. In the pane, `glow -p` or `mdcat
    --paging` when on PATH; otherwise render it with clank's own `html::render_markdown` to a temp
    HTML file and open that in the platform's browser (`open` on macOS, `xdg-open` on Linux), with
    the floating pane not opened at all. Markdown never lands in a plain editor unless the person's
    own configuration says so (see below).
  - Everything else: `$VISUAL`, else `$EDITOR` (split like a shell word list, as git does with
    `core.editor`), else the first of `nvim`, `vim`, `nano`, `vi` on PATH. Name the chosen program
    in the status line.
  - Allow an override in clank's user config (e.g. `editor.open` per extension / `markdown`), so a
    person can choose; document it. Keep it small.
- **Failure.** No usable program, no zellij, an unreadable blob: a one-line reason in the TUI, never
  a panic or a dead pane.

## Tests

In-process only (no zellij, no editor, no browser launched): the selection model (moves, clamps,
skips the summary, scrolls into view); the program choice table (VISUAL/EDITOR splitting, PATH
fallbacks, markdown renderer order and the HTML fallback, config override); the path resolution
(worktree file vs commit blob temp file, refusing escapes); the zellij argv built through
`open_zellij` (floating, title, close-on-exit) asserted as data. Render tests for the highlighted
row and the key hint. Run the gates for the files touched (`zellij_ownership_boundary`,
`zellij_cost_boundary`, `git_boundary`).
