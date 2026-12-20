//! What an agent's input line holds, read from its pane's screen.
//!
//! A veto only. clank's own typing goes into a pane only when this reads
//! the input as empty, and anything it cannot place or read is left alone;
//! a person's order is held back only by shell mode, which it leaves first.
//! It is not a claim that the input stays empty; someone can type after it
//! is read.

use clank_core::Tool;

/// The input, as the screen shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Composer {
    /// Nothing typed: no text, or only the harness's own placeholder.
    Empty,
    /// Something a person typed.
    Draft,
    /// The input is in the harness's shell mode, where ordinary text runs
    /// as a command: Claude's, agy's and Codex 0.179's bounded input line
    /// opens with `!` in place of its prompt, an older Codex's typed text
    /// opens with `!`.
    Shell,
    /// The input could not be found, bounded or read.
    Unreadable,
}

/// What opens an input in shell mode.
const SHELL: char = '!';

/// The glyph each harness draws at the start of its input.
fn prompt(tool: Tool) -> Option<char> {
    match tool {
        Tool::Claude => Some('❯'),
        Tool::Codex => Some('›'),
        Tool::Agy => Some('>'),
        Tool::Grok | Tool::OpenCode => None,
    }
}

/// The colour agy 1.5.30 draws its live prompt glyph in. Each prompt it
/// took is echoed above with the same glyph in bold 34, which is history.
const AGY_GLYPH: &str = "94";

/// The colour agy draws its placeholder in, where the others draw dim.
const AGY_FAINT: &str = "90";

/// The placeholders a harness draws, dim, in an empty input. Dim text that
/// is not one of these is not known to be a placeholder.
fn placeholder(tool: Tool, text: &str) -> bool {
    match tool {
        Tool::Claude => text.starts_with("Try \""),
        Tool::Codex => [
            "Ask Codex to do anything",
            "Explain this codebase",
            "Summarize recent commits",
            "Implement {feature}",
            "Find and fix a bug in @filename",
            "Write tests for @filename",
            "Improve documentation in @filename",
            "Run /review on my current changes",
            "Use /skills to list available skills",
        ]
        .contains(&text),
        // Cut to the pane's width with `...`, so only its opening is known.
        Tool::Agy => text.starts_with("Auto mode: "),
        Tool::Grok | Tool::OpenCode => false,
    }
}

/// One screen character, whether it was drawn dim or reversed, and its
/// colours.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cell {
    c: char,
    dim: bool,
    reverse: bool,
    fg: Option<String>,
    bg: Option<String>,
}

/// Read `tool`'s input from `screen`, a dump of its pane with its colours
/// kept. The input is the last line opening with the harness's prompt and
/// every line it spans, blank ones included: Claude's and agy's between
/// their two rules; Codex's between rules too when it could not learn the
/// terminal's background (0.174.0 to 0.179.0), and the band of background
/// it is drawn on when it could. An input that cannot be bounded that way,
/// or with nothing drawn under it, is unreadable.
pub(crate) fn composer(tool: Tool, screen: &str) -> Composer {
    let Some(glyph) = prompt(tool) else {
        return Composer::Unreadable;
    };
    let Some(lines) = screen.lines().map(cells).collect::<Option<Vec<_>>>() else {
        return Composer::Unreadable;
    };
    let text = |l: &[Cell]| l.iter().map(|c| c.c).collect::<String>();
    // Claude, agy and Codex 0.179 draw `!` where their prompt glyph was
    // while in shell mode, so a line opening with either may be the input.
    let opens = |l: &[Cell]| {
        let Some(c) = l.iter().find(|c| !c.c.is_whitespace()) else {
            return false;
        };
        match tool {
            Tool::Agy => (c.c == glyph && c.fg.as_deref() == Some(AGY_GLYPH)) || c.c == SHELL,
            _ => c.c == glyph || c.c == SHELL,
        }
    };
    let faint = |c: &Cell| c.dim || (tool == Tool::Agy && c.fg.as_deref() == Some(AGY_FAINT));
    let rule = |l: &[Cell]| text(l).trim().starts_with("───");
    let Some(start) = lines.iter().rposition(|l| opens(l)) else {
        return Composer::Unreadable;
    };
    let start = match tool {
        Tool::Claude => claude_shell_footer(&lines, start, &opens, &rule).unwrap_or(start),
        _ => start,
    };
    let first = &lines[start];
    let at = first
        .iter()
        .position(|c| c.c == glyph || c.c == SHELL)
        .expect("found");
    let shell = first[at].c == SHELL;
    let band = first[at].bg.clone();
    let on_band = |l: &[Cell]| !l.is_empty() && band.is_some() && l.iter().all(|c| c.bg == band);
    let ruled = matches!(tool, Tool::Claude | Tool::Agy)
        || shell
        || start.checked_sub(1).is_some_and(|i| rule(&lines[i]));
    // Claude's upper rule is sometimes labelled; its lower one is not
    // assumed to be.
    let (above, spans) = if ruled {
        (
            start.checked_sub(1).is_some_and(|i| rule(&lines[i])),
            lines[start + 1..].iter().position(|l| rule(l)),
        )
    } else {
        (
            start.checked_sub(1).is_some_and(|i| on_band(&lines[i]))
                && first[..at].iter().all(|c| c.bg == band),
            lines[start + 1..].iter().position(|l| !on_band(l)),
        )
    };
    // Without what is drawn above and below it, a prompt is history, or
    // the input is covered or cut off.
    let Some(spans) = spans.filter(|_| above) else {
        return Composer::Unreadable;
    };
    if shell {
        return Composer::Shell;
    }
    // Codex 0.179 draws the `›` of a prompt it already took dim, and its
    // input's too while Esc Esc browses past prompts; only the live
    // input's is not.
    if tool == Tool::Codex && first[at].dim {
        return Composer::Unreadable;
    }
    // Codex marks the chosen row of a popup or picker, and the past prompt
    // being browsed, in reverse video: while one is drawn, keys go to it,
    // and Enter chooses or rewinds.
    if tool == Tool::Codex && lines.iter().flatten().any(|c| c.reverse) {
        return Composer::Unreadable;
    }
    let rest = &lines[start + 1..start + 1 + spans];
    let typed: Vec<&Cell> = first[at + 1..]
        .iter()
        .chain(rest.iter().flatten())
        .filter(|c| !c.c.is_whitespace())
        .collect();
    if typed.is_empty() {
        return Composer::Empty;
    }
    if typed.iter().any(|c| !faint(c)) {
        // Codex runs a line opening with `!` as a local shell command, so
        // text appended to such a draft would run with it.
        if tool == Tool::Codex && typed.first().is_some_and(|c| c.c == SHELL) {
            return Composer::Shell;
        }
        return Composer::Draft;
    }
    let continued = rest.iter().any(|l| !text(l).trim().is_empty());
    if !continued && placeholder(tool, text(&first[at + 1..]).trim()) {
        Composer::Empty
    } else {
        Composer::Unreadable
    }
}

/// The input line above `footer` when `footer` is Claude's shell-mode
/// footer (2.1.353 draws `! for shell mode`): a `!` line straight under
/// the rule that closes a shell-mode input above it, its `!` drawn in the
/// input's colour. It opens like the input it describes, so it is told
/// apart by where it is drawn, not by what it says, which a command could
/// say too.
fn claude_shell_footer(
    lines: &[Vec<Cell>],
    footer: usize,
    opens: &impl Fn(&[Cell]) -> bool,
    rule: &impl Fn(&[Cell]) -> bool,
) -> Option<usize> {
    let bang = |l: &[Cell]| {
        l.iter()
            .find(|c| !c.c.is_whitespace())
            .filter(|c| c.c == SHELL)
            .cloned()
    };
    let lower = footer.checked_sub(1)?;
    let mark = bang(&lines[footer])?;
    if !rule(&lines[lower]) {
        return None;
    }
    let input = lines[..lower].iter().rposition(|l| opens(l))?;
    let closed = lines[input + 1..lower].iter().all(|l| !rule(l));
    let upper = input.checked_sub(1).is_some_and(|i| rule(&lines[i]));
    let drawn_alike = bang(&lines[input]).is_some_and(|c| c.fg.is_some() && c.fg == mark.fg);
    (closed && upper && drawn_alike).then_some(input)
}

/// Whether `screen` positively shows `tool`'s input out of shell mode, empty
/// or holding a draft: what a person's order needs to see after it sent
/// the keys that leave shell mode.
pub(crate) fn out_of_shell(tool: Tool, screen: &str) -> bool {
    matches!(composer(tool, screen), Composer::Empty | Composer::Draft)
}

/// Whether `screen` shows the footer `tool` draws while a turn runs: only
/// Claude's and agy's, the harnesses whose interrupt key is sent only then
/// (`pane_input::deliver`). agy 1.5.30 says `esc to cancel` while a turn
/// runs and `Press up to edit queued messages` while a line waits behind
/// it.
pub(crate) fn turn_running(tool: Tool, screen: &str) -> bool {
    let text: String = screen
        .lines()
        .filter_map(cells)
        .flat_map(|l| l.into_iter().map(|c| c.c))
        .collect::<String>()
        .to_lowercase();
    match tool {
        Tool::Claude => text.contains("esc to interrupt"),
        Tool::Agy => text.contains("esc to cancel") || text.contains("edit queued messages"),
        Tool::Codex | Tool::Grok | Tool::OpenCode => false,
    }
}

/// `line`'s characters with their attributes and colours, or `None` when
/// it holds an escape this cannot follow.
fn cells(line: &str) -> Option<Vec<Cell>> {
    let mut out = Vec::new();
    let mut dim = false;
    let mut reverse = false;
    let mut fg: Option<String> = None;
    let mut bg: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(Cell {
                c,
                dim,
                reverse,
                fg: fg.clone(),
                bg: bg.clone(),
            });
            continue;
        }
        if chars.next() != Some('[') {
            return None;
        }
        let mut params = String::new();
        loop {
            match chars.next()? {
                'm' => break,
                p if p.is_ascii_digit() || p == ';' => params.push(p),
                _ => return None,
            }
        }
        let mut params = params.split(';');
        while let Some(p) = params.next() {
            match p {
                "" | "0" => {
                    dim = false;
                    reverse = false;
                    fg = None;
                    bg = None;
                }
                "2" => dim = true,
                "22" => dim = false,
                "7" => reverse = true,
                "27" => reverse = false,
                "39" => fg = None,
                "49" => bg = None,
                // A colour's own numbers, `5;n` or `2;r;g;b`, are not
                // attributes: a `2` among them is not dim.
                "38" | "48" | "58" => {
                    let colour = match params.next() {
                        Some("5") => params.next().map(|n| format!("5;{n}")),
                        Some("2") => {
                            let rgb: Vec<&str> = params.by_ref().take(3).collect();
                            (rgb.len() == 3).then(|| format!("2;{}", rgb.join(";")))
                        }
                        _ => None,
                    }?;
                    match p {
                        "38" => fg = Some(colour),
                        "48" => bg = Some(colour),
                        _ => {}
                    }
                }
                p if p.len() == 2 && p.starts_with('4') => bg = Some(p.to_string()),
                p if p.len() == 2 && (p.starts_with('3') || p.starts_with('9')) => {
                    fg = Some(p.to_string())
                }
                _ => {}
            }
        }
    }
    Some(out)
}

/// Screens drawn the way each harness draws its input, for tests here and
/// at the write boundary.
#[cfg(test)]
pub(crate) mod fixtures {
    pub(crate) const DIM: &str = "\u{1b}[2m";
    pub(crate) const RESET: &str = "\u{1b}[0m";
    pub(crate) const RULE: &str = "────────────────────────────────";
    pub(crate) const BAND: &str = "\u{1b}[48;2;65;69;76m";

    /// Claude's input between its two rules, under some history that
    /// echoes earlier prompts with the same glyph.
    pub(crate) fn claude(input: &[&str]) -> String {
        format!(
            "❯ an old prompt\n● done\n\n{RULE}\n{}\n{RULE}\n  {DIM}? for shortcuts{RESET}",
            input.join("\n")
        )
    }

    /// agy's input between its rules, a leading `>` drawn in its glyph's
    /// colour, under an echo of an earlier prompt with the same glyph in
    /// another, and its idle footer.
    pub(crate) fn agy(input: &[&str]) -> String {
        let rule = format!("\u{1b}[90m{RULE}{RESET}");
        let rows: Vec<String> = input
            .iter()
            .enumerate()
            .map(|(i, l)| match (i, l.strip_prefix('>')) {
                (0, Some(rest)) => format!("\u{1b}[94m>{RESET}{rest}"),
                _ => l.to_string(),
            })
            .collect();
        format!(
            "{rule}\n\u{1b}[34;1m> an old prompt{RESET}\n  done\n\n{rule}\n{}\n{rule}\n\u{1b}[90m? for shortcuts{RESET}",
            rows.join("\n")
        )
    }

    /// Codex's input on its 40-column band, a blank band row above and
    /// below it, under some history, and its footer off the band.
    pub(crate) fn codex(input: &[&str]) -> String {
        let banded = |l: &str| format!("{BAND}{l:<40}\u{1b}[49m");
        let rows: Vec<String> = std::iter::once("")
            .chain(input.iter().copied())
            .chain(std::iter::once(""))
            .map(banded)
            .collect();
        format!(
            "› an old prompt\n• done\n\n{}\n\u{1b}[m  {DIM}100% context left · ? for shortcuts{RESET}",
            rows.join("\n")
        )
    }

    /// A Codex 0.179.0 screen, as `zellij action dump-screen --ansi`
    /// captured it (tests/fixtures/codex_screens/0.179.0/CONDITIONS).
    pub(crate) fn codex_0_179(name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/codex_screens/0.179.0/{name}.ansi",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn an_empty_input_or_a_known_placeholder_is_empty() {
        assert_eq!(composer(Tool::Claude, &claude(&["❯ "])), Composer::Empty);
        assert_eq!(
            composer(
                Tool::Claude,
                &claude(&[&format!("❯ {DIM}Try \"fix lint errors\"{RESET}")])
            ),
            Composer::Empty
        );
        assert_eq!(composer(Tool::Codex, &codex(&["› "])), Composer::Empty);
        assert_eq!(
            composer(
                Tool::Codex,
                &codex(&[&format!("› {DIM}Ask Codex to do anything{RESET}")])
            ),
            Composer::Empty
        );
    }

    /// A draft on the prompt line, on a continuation line under a blank
    /// first line, or wrapped over several lines, is a draft.
    #[test]
    fn a_draft_anywhere_in_the_input_is_a_draft() {
        for input in [
            &["❯ half a thought"][..],
            &["❯ ", "  unfinished draft"],
            &["❯ a long line that the terminal", "  wrapped onto a second"],
        ] {
            assert_eq!(
                composer(Tool::Claude, &claude(input)),
                Composer::Draft,
                "{input:?}"
            );
        }
        for input in [
            &["› half a thought"][..],
            &["› ", "  unfinished draft"],
            &["› a long line that the terminal", "  wrapped onto a second"],
        ] {
            assert_eq!(
                composer(Tool::Codex, &codex(input)),
                Composer::Draft,
                "{input:?}"
            );
        }
    }

    /// Claude's interrupt hint, wherever it is drawn and however styled,
    /// says a turn runs; an idle screen has none.
    #[test]
    fn claudes_interrupt_hint_is_a_running_turn() {
        let running = format!(
            "✻ Thinking… (3s · {DIM}esc to interrupt{RESET})\n{}",
            claude(&["❯ "])
        );
        assert!(turn_running(Tool::Claude, &running));
        assert!(!turn_running(Tool::Claude, &claude(&["❯ "])));
    }

    /// Dim text is a placeholder only when it is a known one: anything
    /// else dim, or dim text over more lines, cannot be read as empty.
    #[test]
    fn dim_text_alone_is_not_a_placeholder() {
        let dim = |t: &str| format!("❯ {DIM}{t}{RESET}");
        assert_eq!(
            composer(Tool::Claude, &claude(&[&dim("a styled draft")])),
            Composer::Unreadable
        );
        assert_eq!(
            composer(
                Tool::Claude,
                &claude(&[&dim("Try \"x\""), &format!("  {DIM}more{RESET}")])
            ),
            Composer::Unreadable
        );
        assert_eq!(
            composer(
                Tool::Codex,
                &codex(&[&format!("› {DIM}a styled draft{RESET}")])
            ),
            Composer::Unreadable
        );
    }

    /// The lines Claude Code 2.1.280 and Codex drew around an empty input,
    /// as `zellij action dump-screen --ansi` captured them: Claude's
    /// labelled upper rule and its prompt followed by a no-break space;
    /// Codex's input on a band, its truecolour SGR carrying a bare `2`.
    #[test]
    fn captured_empty_inputs_are_empty() {
        let attrs = "\u{1b}[49m\u{1b}[29m\u{1b}[28m\u{1b}[27m\u{1b}[25m\u{1b}[25m";
        let rule = |label: &str| {
            format!(
                "\u{1b}[38;2;136;136;136m{attrs}\u{1b}[22m\u{1b}[24m\u{1b}[22m\u{1b}[23m{RULE}{label}"
            )
        };
        let claude = format!(
            "{}\n\u{1b}[m❯\u{a0}\n{}\n\u{1b}[m  ⏵⏵ auto mode on",
            rule(" repo · claude ─"),
            rule("")
        );
        assert_eq!(composer(Tool::Claude, &claude), Composer::Empty);
        assert_eq!(
            composer(Tool::Claude, &claude.replace('\u{a0}', "\u{a0}draft")),
            Composer::Draft
        );
        let band =
            "\u{1b}[39m\u{1b}[48;2;65;69;76m\u{1b}[29m\u{1b}[28m\u{1b}[27m\u{1b}[25m\u{1b}[25m";
        let blank = format!(
            "{band}\u{1b}[22m\u{1b}[24m\u{1b}[22m\u{1b}[23m{}",
            " ".repeat(40)
        );
        let codex = format!(
            "\n{blank}\n{band}\u{1b}[1m\u{1b}[24m\u{1b}[22m\u{1b}[1m\u{1b}[23m›{band}\u{1b}[22m\u{1b}[24m\u{1b}[22m\u{1b}[23m {band}\u{1b}[22m\u{1b}[24m\u{1b}[2m\u{1b}[23mAsk Codex to do anything{band}\u{1b}[22m\u{1b}[24m\u{1b}[22m\u{1b}[23m   \n{blank}\n\u{1b}[m  GPT high · ~/src"
        );
        assert_eq!(composer(Tool::Codex, &codex), Composer::Empty);
        assert_eq!(
            composer(
                Tool::Codex,
                &codex.replace("Ask Codex to do anything", "Ask Codex x")
            ),
            Composer::Unreadable,
            "dim, but not a known placeholder"
        );
    }

    /// A colour's own numbers are not attributes: the `2` in a truecolour
    /// or 256-colour SGR does not make text dim.
    #[test]
    fn a_colour_is_not_dimness() {
        let dim_of = |s: &str| cells(s).unwrap().iter().map(|c| c.dim).collect::<Vec<_>>();
        assert_eq!(dim_of("\u{1b}[38;2;1;2;3mx"), [false]);
        assert_eq!(dim_of("\u{1b}[48;5;2mx"), [false]);
        assert_eq!(dim_of("\u{1b}[38;2;9;9;9;2mx"), [true]);
    }

    /// Reverse video starts at a 7 and ends at a 27 or a reset.
    #[test]
    fn reverse_video_is_read_until_it_ends() {
        let reverse_of = |s: &str| {
            cells(s)
                .unwrap()
                .iter()
                .map(|c| c.reverse)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            reverse_of("a\u{1b}[7mb\u{1b}[27mc\u{1b}[7md\u{1b}[0me\u{1b}[7mf\u{1b}[mg"),
            [false, true, false, true, false, true, false]
        );
    }

    /// Blank rows inside the input are part of it, wherever they fall: a
    /// draft before, between or after them is still a draft.
    #[test]
    fn blank_rows_do_not_end_the_input() {
        for input in [
            &["❯ ", "", "  unfinished draft"][..],
            &["❯ first", "", "  second"],
            &["❯ ", "  draft", ""],
        ] {
            assert_eq!(
                composer(Tool::Claude, &claude(input)),
                Composer::Draft,
                "{input:?}"
            );
        }
        for input in [
            &["› ", "", "  unfinished draft"][..],
            &["› first", "", "  second"],
            &["› ", "  draft", ""],
        ] {
            assert_eq!(
                composer(Tool::Codex, &codex(input)),
                Composer::Draft,
                "{input:?}"
            );
        }
        assert_eq!(
            composer(Tool::Codex, &codex(&["› ", "", ""])),
            Composer::Empty
        );
    }

    /// A Codex prompt off any band, or whose band runs to the end of the
    /// screen, is not an input this can bound.
    #[test]
    fn a_codex_prompt_without_its_band_is_unreadable() {
        let history_only = "› an old prompt\n• done\n\n  footer";
        assert_eq!(composer(Tool::Codex, history_only), Composer::Unreadable);
        let cut = format!("{BAND}   \n{BAND}› \n{BAND}  more");
        assert_eq!(composer(Tool::Codex, &cut), Composer::Unreadable);
    }

    /// Claude's bash mode: the bounded input line opens with `!` where its
    /// prompt was, with or without a command typed after it. Synthetic,
    /// from the 2.1.308 renderer's description (`!` in place of the `❯`
    /// pointer, between its rules); the evidence row a human records from
    /// a live `--ansi` dump replaces it.
    #[test]
    fn claudes_bash_mode_is_shell() {
        assert_eq!(composer(Tool::Claude, &claude(&["! "])), Composer::Shell);
        assert_eq!(
            composer(Tool::Claude, &claude(&["! git push"])),
            Composer::Shell
        );
        assert_eq!(
            composer(Tool::Claude, &claude(&["  ! ", "  more"])),
            Composer::Shell
        );
        assert_eq!(
            composer(Tool::Claude, &claude(&["❯ a ! in the middle"])),
            Composer::Draft,
            "only the line's opening marks the mode"
        );
        let unbounded = format!("{RULE}\n! git push\n  still going");
        assert_eq!(composer(Tool::Claude, &unbounded), Composer::Unreadable);
    }

    /// A Codex draft opening with `!` is its shell command, so it reads as
    /// shell; a `!` later in a draft does not.
    #[test]
    fn a_codex_bang_draft_is_shell() {
        assert_eq!(composer(Tool::Codex, &codex(&["› !git"])), Composer::Shell);
        assert_eq!(
            composer(Tool::Codex, &codex(&["›   !git push"])),
            Composer::Shell
        );
        assert_eq!(
            composer(Tool::Codex, &codex(&["› hello !"])),
            Composer::Draft
        );
    }

    /// An input that cannot be placed or bounded is left alone: covered by
    /// a dialog, with no rule under it, a prompt that is only history, a
    /// harness without one, or an escape this cannot follow.
    #[test]
    fn an_input_that_cannot_be_placed_is_unreadable() {
        let covered = "❯ an old prompt\n● done\n╭ Allow this tool? ╮\n│ 1. Yes │\n╰────╯";
        assert_eq!(composer(Tool::Claude, covered), Composer::Unreadable);
        let unbounded = format!("{RULE}\n❯ \n  still going");
        assert_eq!(composer(Tool::Claude, &unbounded), Composer::Unreadable);
        assert_eq!(
            composer(Tool::Codex, "› \n  never ends"),
            Composer::Unreadable
        );
        assert_eq!(composer(Tool::Grok, &claude(&["❯ "])), Composer::Unreadable);
        assert_eq!(
            composer(Tool::Claude, &claude(&["❯ \u{1b}]8;;x"])),
            Composer::Unreadable
        );
    }

    /// A screen agy drew, as `zellij action dump-screen --ansi` captured it:
    /// 1.5.30's by name (2026-12-13, a 50-column pane;
    /// `docs/harness-support.toml`), 1.6.1's under `1.6.1/` (its `CONDITIONS`).
    fn captured(name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/agy_screens/{name}.ansi",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// agy's input between its two rules: empty idle, after an Esc, while
    /// a turn runs or with a line queued behind it, and under its launch
    /// placeholder, is empty; text typed into it, over one line or two, or
    /// opening with a `!` after clank's space, is a draft.
    #[test]
    fn agys_captured_inputs_read_as_drawn() {
        for name in [
            "idle-after-turn",
            "after-idle-esc",
            "running-empty-input",
            "queued-right-after-cr",
            "fresh-idle",
        ] {
            assert_eq!(
                composer(Tool::Agy, &captured(name)),
                Composer::Empty,
                "{name}"
            );
        }
        for name in ["draft-single", "multiline-lf", "space-bang-draft"] {
            assert_eq!(
                composer(Tool::Agy, &captured(name)),
                Composer::Draft,
                "{name}"
            );
        }
    }

    /// The synthetic agy input reads as the captured ones do.
    #[test]
    fn agys_synthetic_input_reads_as_captured() {
        assert_eq!(composer(Tool::Agy, &agy(&["> "])), Composer::Empty);
        assert_eq!(composer(Tool::Agy, &agy(&[">  x"])), Composer::Draft);
        assert_eq!(composer(Tool::Agy, &agy(&["!"])), Composer::Shell);
    }

    /// agy's footer says a turn runs, or that a line waits behind one; idle,
    /// even straight after an Esc, it says neither.
    #[test]
    fn agys_footer_is_a_running_turn() {
        assert!(turn_running(Tool::Agy, &captured("running-empty-input")));
        assert!(turn_running(Tool::Agy, &captured("queued-right-after-cr")));
        for idle in [
            "idle-after-turn",
            "after-idle-esc",
            "fresh-idle",
            "draft-single",
        ] {
            assert!(!turn_running(Tool::Agy, &captured(idle)), "{idle}");
        }
    }

    /// agy's bash mode puts `!` where its prompt glyph was, with or
    /// without a command typed after it.
    #[test]
    fn agys_bash_mode_is_shell() {
        assert_eq!(
            composer(Tool::Agy, &captured("bang-empty")),
            Composer::Shell
        );
        assert_eq!(
            composer(Tool::Agy, &captured("bang-echo-hi")),
            Composer::Shell
        );
    }

    /// agy echoes each prompt it took with its own glyph, and its slash
    /// menu marks the chosen row with one under the input: neither is an
    /// input, so a screen whose input is cut off, or covered by the menu,
    /// is unreadable rather than read from either.
    #[test]
    fn agys_echoes_and_menu_are_not_its_input() {
        assert_eq!(
            composer(Tool::Agy, &captured("slash-popup")),
            Composer::Unreadable
        );
        let idle = captured("idle-after-turn");
        let lines: Vec<&str> = idle.lines().collect();
        let input = lines
            .iter()
            .rposition(|l| l.contains("\u{1b}[94m"))
            .expect("the live glyph");
        let cut = lines[..input].join("\n");
        assert!(cut.contains("> say PING-IDLE"), "an echo remains");
        assert_eq!(composer(Tool::Agy, &cut), Composer::Unreadable);
        let placeholder = captured("fresh-idle").replace("Auto mode:", "Plan mode:");
        assert_eq!(
            composer(Tool::Agy, &placeholder),
            Composer::Unreadable,
            "faint, but not a known placeholder"
        );
    }

    /// A screen from the shell-mode exit captures
    /// (tests/fixtures/shell_exit/CONDITIONS).
    fn shell_exit(tool: &str, name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/shell_exit/{tool}/{name}.ansi",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// Claude Code 2.1.353, agy 1.6.1 and Codex 0.179.0 in shell mode, one
    /// line or two, and after one round of the exit keys has emptied only
    /// the second line, read as shell. Out of it, the input is empty, and a
    /// draft once words are typed.
    #[test]
    fn the_shell_exit_captures_read_as_drawn() {
        for (dir, tool) in [
            ("claude", Tool::Claude),
            ("agy", Tool::Agy),
            ("codex", Tool::Codex),
        ] {
            for (expected, names) in [
                (
                    Composer::Shell,
                    &["bang-git", "bang-multiline", "bang-multiline-after"][..],
                ),
                (
                    Composer::Empty,
                    &["after-exit", "bang-multiline-after2", "exit-keys-on-empty"],
                ),
                (Composer::Draft, &["typed-after-exit"]),
            ] {
                for name in names {
                    assert_eq!(
                        composer(tool, &shell_exit(dir, name)),
                        expected,
                        "{dir}/{name}"
                    );
                }
            }
        }
    }

    /// After the exit keys, a person's order sees Claude's, agy's and Codex
    /// 0.179's input out of shell mode, empty or with words typed; in shell
    /// mode, or on a screen with no input, it does not.
    #[test]
    fn the_input_is_seen_out_of_shell_mode_once_left() {
        for (dir, tool) in [
            ("claude", Tool::Claude),
            ("agy", Tool::Agy),
            ("codex", Tool::Codex),
        ] {
            for name in ["after-exit", "bang-multiline-after2", "typed-after-exit"] {
                assert!(out_of_shell(tool, &shell_exit(dir, name)), "{dir}/{name}");
            }
            for name in ["bang-git", "bang-multiline-after"] {
                assert!(!out_of_shell(tool, &shell_exit(dir, name)), "{dir}/{name}");
            }
        }
        assert!(!out_of_shell(Tool::Codex, "› \n never ends"));
        assert!(!out_of_shell(Tool::Grok, &claude(&["❯ "])));
    }

    /// Claude's `! for shell mode` footer, under the rule closing its
    /// shell-mode input, is not the input: a command spelling the footer's
    /// words is still shell mode, and the footer with no shell input above
    /// it, or drawn in another colour than the input's `!`, leaves the
    /// screen unreadable.
    #[test]
    fn claudes_shell_footer_is_told_apart_by_where_it_is_drawn() {
        let captured = shell_exit("claude", "bang-git");
        let spelt = captured.replace("git status --short", "for shell mode");
        assert_eq!(composer(Tool::Claude, &spelt), Composer::Shell);
        let lines: Vec<&str> = captured.lines().collect();
        let input = lines
            .iter()
            .position(|l| l.contains("git status --short"))
            .unwrap();
        let mut without = lines.clone();
        without.remove(input);
        without.remove(input - 1);
        assert_eq!(
            composer(Tool::Claude, &without.join("\n")),
            Composer::Unreadable
        );
        let mut recoloured = lines.clone();
        let footer = recoloured.last().unwrap().replace("253;93;177", "1;2;3");
        *recoloured.last_mut().unwrap() = &footer;
        assert_eq!(
            composer(Tool::Claude, &recoloured.join("\n")),
            Composer::Unreadable
        );
    }

    /// agy 1.6.1 draws its input as 1.5.30 did, at 50 and 120 columns:
    /// empty idle with or without its placeholder, above a background
    /// task's panel, after an Esc or while a turn runs is empty; a typed draft, wrapped or
    /// spelling the placeholder in the default colour, is a draft; `!` is
    /// shell mode; the slash menu, the model picker and the trust question
    /// cover the input and are unreadable.
    #[test]
    fn agy_1_6_1_captured_inputs_read_as_drawn() {
        for (expected, names) in [
            (
                Composer::Empty,
                &[
                    "50-fresh-idle",
                    "50-cleared-idle",
                    "50-after-bang",
                    "50-running-empty-input",
                    "50-queued-right-after-cr",
                    "50-idle-after-turn",
                    "50-after-bang-run",
                    "120-idle-after-turn",
                    "120-task-panel-idle",
                    "120-task-panel-table-history",
                    "120-after-idle-esc",
                    "120-after-task-exit",
                ][..],
            ),
            (
                Composer::Draft,
                &[
                    "50-draft-single",
                    "50-draft-wrapped",
                    "50-running-draft",
                    "120-draft-wrapped",
                    "120-placeholder-text-typed",
                ],
            ),
            (Composer::Shell, &["50-bang-empty", "50-bang-echo-hi"]),
            (
                Composer::Unreadable,
                &["50-slash-popup", "50-model-picker", "50-trust-dialog"],
            ),
        ] {
            for name in names {
                assert_eq!(
                    composer(Tool::Agy, &captured(&format!("1.6.1/{name}"))),
                    expected,
                    "{name}"
                );
            }
        }
    }

    /// agy 1.6.1's footer says `esc to cancel` while a turn runs and
    /// `Press up to edit queued messages` while a line waits behind it; idle,
    /// with a background task listed, or after one Esc, it says neither.
    #[test]
    fn agy_1_6_1_footer_is_a_running_turn() {
        for running in [
            "50-running-empty-input",
            "50-running-draft",
            "50-queued-right-after-cr",
        ] {
            assert!(
                turn_running(Tool::Agy, &captured(&format!("1.6.1/{running}"))),
                "{running}"
            );
        }
        for idle in [
            "50-fresh-idle",
            "50-cleared-idle",
            "50-draft-single",
            "50-idle-after-turn",
            "120-task-panel-idle",
            "120-after-idle-esc",
        ] {
            assert!(
                !turn_running(Tool::Agy, &captured(&format!("1.6.1/{idle}"))),
                "{idle}"
            );
        }
    }

    /// Synthetic cuts of a 1.6.1 capture with its task panel: a screen
    /// ending above the live glyph keeps only echoed prompts, one ending on
    /// the input row loses its lower rule, and one starting on it loses its
    /// upper rule; and faint text that is not the known placeholder. Each is
    /// unreadable, never empty.
    #[test]
    fn agy_1_6_1_cut_screens_are_unreadable() {
        let screen = captured("1.6.1/120-task-panel-idle");
        let lines: Vec<&str> = screen.lines().collect();
        let input = lines
            .iter()
            .rposition(|l| l.contains("\u{1b}[94m") && l.contains('>'))
            .expect("the live glyph");
        let above = lines[..input].join("\n");
        assert!(
            above.contains("> Start the shell command"),
            "an echo remains"
        );
        assert_eq!(composer(Tool::Agy, &above), Composer::Unreadable);
        let through = lines[..=input].join("\n");
        assert_eq!(composer(Tool::Agy, &through), Composer::Unreadable);
        let from = lines[input..].join("\n");
        assert_eq!(composer(Tool::Agy, &from), Composer::Unreadable);
        let other = captured("1.6.1/50-fresh-idle").replace("Auto mode:", "Plan mode:");
        assert_eq!(composer(Tool::Agy, &other), Composer::Unreadable);
    }

    /// Codex 0.179.0's input between its rules, at 50 and 120 columns:
    /// empty idle under its placeholder or without it, after a turn, after
    /// one Esc, while a turn runs or a line is queued behind it, and after
    /// an Esc interrupted a turn, is empty; typed text, wrapped, under a
    /// blank row, over two lines, spelling the placeholder undimmed, or
    /// typed while a turn runs, is a draft; `!` is shell mode; and the
    /// launch notice, the slash menu and the model picker, each with a
    /// row in reverse video, and Esc Esc browsing past prompts, are
    /// unreadable.
    #[test]
    fn codex_0_179_captured_inputs_read_as_drawn() {
        for (expected, names) in [
            (
                Composer::Empty,
                &[
                    "50-fresh-idle",
                    "50-cleared-idle",
                    "50-running-first-turn",
                    "50-idle-after-turn",
                    "50-after-idle-esc",
                    "50-running-empty-input",
                    "50-queued-after-tab",
                    "50-queued-later",
                    "50-after-running-esc",
                    "120-idle-after-turn",
                    "120-cleared-idle",
                    "120-after-bang",
                ][..],
            ),
            (
                Composer::Draft,
                &[
                    "50-draft-single",
                    "50-draft-wrapped",
                    "50-draft-under-blank",
                    "50-multiline-typed",
                    "50-placeholder-text-typed",
                    "50-running-draft",
                    "120-draft-wrapped",
                ],
            ),
            (Composer::Shell, &["120-bang-empty", "120-bang-echo-hi"]),
            (
                Composer::Unreadable,
                &[
                    "50-launch-notice",
                    "50-launch-notice-draft",
                    "50-slash-menu",
                    "50-model-picker",
                    "50-browsing",
                ],
            ),
        ] {
            for name in names {
                assert_eq!(
                    composer(Tool::Codex, &codex_0_179(name)),
                    expected,
                    "{name}"
                );
            }
        }
    }

    /// A Codex screen of the releases the user's agents ran, captured the
    /// same way (tests/fixtures/codex_screens/older/CONDITIONS).
    fn codex_older(name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/codex_screens/older/{name}.ansi",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// With no answer to its background query in time, Codex 0.174.0 and
    /// 0.177.3 draw their empty input between rules, as 0.179.0 does, and
    /// it is empty; 0.169.1 and 0.172.0 draw it with neither rules nor a
    /// band, and it is unreadable.
    #[test]
    fn older_codex_inputs_without_a_background_read_as_drawn() {
        for (version, expected) in [
            ("0.174.0", Composer::Empty),
            ("0.177.3", Composer::Empty),
            ("0.172.0", Composer::Unreadable),
            ("0.169.1", Composer::Unreadable),
        ] {
            assert_eq!(
                composer(Tool::Codex, &codex_older(&format!("{version}-fresh-idle"))),
                expected,
                "{version}"
            );
        }
    }

    /// Synthetic cuts of 0.179.0 captures, each unreadable, never empty or
    /// a draft: a screen ending above the input's upper rule, whose last
    /// `›` is a past prompt drawn on a band with its glyph dim; one ending
    /// on the input row, without its lower rule; one starting on it,
    /// without its upper rule; Esc Esc browsing with the browsed prompt
    /// scrolled away, so nothing is reversed and only the input's dim
    /// glyph tells it; the launch notice over an empty input, whose
    /// reversed row alone tells it; and dim text that is not the
    /// placeholder.
    #[test]
    fn codex_0_179_cut_screens_are_unreadable() {
        let screen = codex_0_179("50-idle-after-turn");
        let lines: Vec<&str> = screen.lines().collect();
        let input = lines
            .iter()
            .rposition(|l| l.contains("Ask Codex to do anything"))
            .expect("the input");
        let history = lines[..input - 1].join("\n");
        assert!(
            history.contains("Reply with just the word OK."),
            "a past prompt"
        );
        assert_eq!(composer(Tool::Codex, &history), Composer::Unreadable);
        let through = lines[..=input].join("\n");
        assert_eq!(composer(Tool::Codex, &through), Composer::Unreadable);
        let from = lines[input..].join("\n");
        assert_eq!(composer(Tool::Codex, &from), Composer::Unreadable);

        let browsing = codex_0_179("50-browsing");
        let lines: Vec<&str> = browsing.lines().collect();
        let rule = lines
            .iter()
            .rposition(|l| l.contains("Ask Codex to do anything"))
            .expect("the input")
            - 1;
        let scrolled = lines[rule..].join("\n");
        assert!(!scrolled.contains("\u{1b}[7m"), "nothing reversed");
        assert_eq!(composer(Tool::Codex, &scrolled), Composer::Unreadable);

        let notice = codex_0_179("50-launch-notice");
        let fresh = codex_0_179("50-fresh-idle");
        let input_of = |s: &str| {
            let lines: Vec<&str> = s.lines().collect();
            let at = lines
                .iter()
                .rposition(|l| l.contains("Ask Codex to do anything"))
                .unwrap();
            lines[at - 1..=at + 1].join("\n")
        };
        assert_eq!(input_of(&notice), input_of(&fresh), "the same empty input");
        assert_eq!(composer(Tool::Codex, &notice), Composer::Unreadable);

        let other = fresh.replace("Ask Codex to do anything", "Ask Codex x");
        assert_eq!(composer(Tool::Codex, &other), Composer::Unreadable);
    }
}
