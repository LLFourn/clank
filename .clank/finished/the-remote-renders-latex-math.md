# the-remote-renders-latex-math
# The remote renders LaTeX math

## Why

LLFourn: "can you add latex rendering support for those backends that support outputting latex
markdown math stuff." Models in every harness clank shows (Claude, Codex, Grok, agy) write math as
LaTeX inside markdown — `$…$`, `$$…$$`, and (GPT/Gemini especially) `\(…\)` / `\[…\]`. The web
remote shows it as raw TeX source.

## Where

All prose on the page goes through one renderer: `crates/cli/src/cli/html.rs` `render_markdown` /
`render_markdown_lines` (pulldown-cmark 0.13, raw HTML escaped, destinations allow-listed, fenced
code highlighted). The page (`crates/web/assets/page.html`) inserts that markup as-is; its CSP is
`script-src 'self' 'nonce-…'; font-src 'self'` — no external scripts or fonts.

## Change

- Turn on pulldown-cmark's `Options::ENABLE_MATH` in `render_markdown_with`, and render its
  `InlineMath` / `DisplayMath` events to **MathML on the server** with a pure-Rust LaTeX→MathML
  crate (evaluate `pulldown-latex` and `latex2mathml`; pick on coverage of common TeX, maintenance,
  licence compatible with the release's licence checks, and no build-time or runtime JS). MathML
  Core renders natively in current Chrome, Safari and Firefox: no script, no font, no CSP change.
  Rejected: vendoring KaTeX/MathJax client-side (hundreds of KB of JS plus fonts in the page, a
  second renderer beside the Rust one, and a DOM pass after every live frame).
- `\(…\)` and `\[…\]` delimiters: map them to the math events too, but never inside code spans or
  fenced/indented code, and never when the backslash is itself escaped. Do this in a way that
  cannot change how any non-math text renders (prefer acting on pulldown-cmark's text events over
  a regex pass on the raw source; justify the choice).
- Safety stays by construction: the converter's output is markup clank generates from a parse,
  never the input echoed. Characters from the TeX source that land in the MathML (identifiers,
  `\text{…}`) are escaped. If the converter rejects an expression, show the original TeX as
  escaped inline code (or a code block for display math), with nothing lost.
- False positives: currency like `$5 and $10` must stay text (pulldown-cmark's math rules already
  require no space inside the delimiters — test it, don't assume it).
- Styling: display math centred/blocked and scrollable horizontally on narrow screens; inline math
  sized to the prose; both readable in light and dark.

## Tests (in-process: `cargo test -p clank --lib cli::html`)

- Inline, display, `\(…\)`, `\[…\]` render to `<math>`; display carries `display="block"`.
- Code spans and fenced blocks containing `$x$` or `\(x\)` are untouched.
- Currency text stays text.
- An expression the converter rejects falls back to escaped TeX; `<script>` / `</math><script>`
  inside TeX (including `\text{}`) never yields live markup.
- Existing markdown, sanitisation and highlighting tests unchanged.
- The new dependency passes the licence/notice gates (`scripts/notices/check.sh`, workspace
  licence tests); regenerate the notices.

Out of scope: math in the TUI; client-side editing previews.
