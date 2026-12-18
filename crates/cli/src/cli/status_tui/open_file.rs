//! Opening one of a commit's files from its page: which bytes, which
//! program, and where it runs.
//!
//! The file is the one in the worktree, since the person wants to read
//! or edit what is there now. Only when nothing is at that path any more
//! is the commit's own version shown, as a read-only copy whose name
//! carries the commit, so nothing pretends to be the live file.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::lifecycle::CommitSha;

/// What is at a commit's path in the worktree now.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Worktree {
    /// A readable file, by its real path: every link on the way
    /// resolved, and inside the repo.
    Live(PathBuf),
    /// Nothing there, so the commit's version is the one to show.
    Missing,
}

/// Why a worktree path will not be opened.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// The path, or a link on it, leads out of the repo.
    Escapes(String),
    /// Something is there, but it cannot be read as a file.
    Unreadable(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Escapes(why) | Refused::Unreadable(why) => f.write_str(why),
        }
    }
}

/// `rel` as a path that can only name something beneath where it is
/// joined: `None` for an absolute path, `..`, or an empty one.
fn beneath(rel: &str) -> Option<&Path> {
    let path = Path::new(rel);
    let mut parts = path.components().peekable();
    parts.peek()?;
    parts
        .all(|c| matches!(c, Component::Normal(_)))
        .then_some(path)
}

/// Resolve `rel` in the worktree at `repo`.
///
/// A missing path is not an error: it is what the commit's version is
/// for. A dangling link counts as missing too, since that version comes
/// from git and follows nothing. An existing target is followed through
/// every link and refused unless it lands inside the repo.
pub(super) fn resolve_worktree(repo: &Path, rel: &str) -> Result<Worktree, Refused> {
    let Some(path) = beneath(rel) else {
        return Err(Refused::Escapes(format!(
            "{rel}: not a path inside the repo"
        )));
    };
    let root = std::fs::canonicalize(repo)
        .map_err(|e| Refused::Unreadable(format!("{}: {e}", repo.display())))?;
    let real = match std::fs::canonicalize(repo.join(path)) {
        Ok(real) => real,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Worktree::Missing);
        }
        Err(e) => return Err(Refused::Unreadable(format!("{rel}: {e}"))),
    };
    if !real.starts_with(&root) {
        return Err(Refused::Escapes(format!(
            "{rel} leads outside the repo, to {}: not opened",
            real.display()
        )));
    }
    let kind = std::fs::metadata(&real)
        .map_err(|e| Refused::Unreadable(format!("{rel}: {e}")))?
        .file_type();
    // Before any open: opening a named pipe waits for a writer, and this
    // runs on the TUI's key handler.
    if !kind.is_file() {
        return Err(Refused::Unreadable(format!(
            "{rel} is {} now, not a file",
            not_a_file(kind)
        )));
    }
    std::fs::File::open(&real).map_err(|e| Refused::Unreadable(format!("{rel}: {e}")))?;
    Ok(Worktree::Live(real))
}

fn not_a_file(kind: std::fs::FileType) -> &'static str {
    use std::os::unix::fs::FileTypeExt;
    if kind.is_dir() {
        "a directory"
    } else if kind.is_fifo() {
        "a named pipe"
    } else if kind.is_socket() {
        "a socket"
    } else if kind.is_block_device() || kind.is_char_device() {
        "a device"
    } else {
        "something else"
    }
}

/// What the program choice reads from the machine, injected so the
/// choice can be tested without the developer's environment.
pub(super) trait Host {
    fn var(&self, name: &str) -> Option<String>;
    /// Whether `program` would run: a path to an executable, or a name
    /// found on `PATH`.
    fn on_path(&self, program: &str) -> bool;
}

/// What shows a file.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Program {
    /// Run in a floating pane with the file's path appended. `from` says
    /// where the choice came from, for the status line.
    Pane { argv: Vec<String>, from: String },
    /// Markdown rendered by clank to an HTML page for the platform's
    /// browser; no pane.
    Browser,
}

fn is_markdown(ext: &str) -> bool {
    matches!(ext, "md" | "markdown")
}

fn extension(rel: &str) -> Option<String> {
    Path::new(rel)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
}

/// The program that shows `rel`, in order: the person's `open.<ext>`;
/// for markdown a terminal renderer, else the browser; then `$VISUAL`,
/// `$EDITOR`, and the first common editor on `PATH`.
///
/// A program the person named that cannot be found is an error rather
/// than a fallback: silently opening something else would hide the
/// mistake. Markdown reaches a plain editor only through `open.md`.
pub(super) fn choose(
    rel: &str,
    overrides: &BTreeMap<String, Vec<String>>,
    host: &impl Host,
) -> Result<Program, String> {
    let ext = extension(rel);
    if let Some((key, argv)) = ext.as_ref().and_then(|e| overrides.get_key_value(e)) {
        return named(argv.clone(), &format!("open.{key}"), host);
    }
    if ext.as_deref().is_some_and(is_markdown) {
        for (program, flag) in [("glow", "-p"), ("mdcat", "--paging")] {
            if host.on_path(program) {
                return Ok(Program::Pane {
                    argv: vec![program.to_string(), flag.to_string()],
                    from: "PATH".to_string(),
                });
            }
        }
        return Ok(Program::Browser);
    }
    for var in ["VISUAL", "EDITOR"] {
        let Some(raw) = host.var(var).filter(|v| !v.trim().is_empty()) else {
            continue;
        };
        let argv = shell_words::split(&raw)
            .map_err(|e| format!("${var} is not a word list ({e}): {raw}"))?;
        return named(argv, &format!("${var}"), host);
    }
    for program in ["nvim", "vim", "nano", "vi"] {
        if host.on_path(program) {
            return Ok(Program::Pane {
                argv: vec![program.to_string()],
                from: "PATH".to_string(),
            });
        }
    }
    Err("no editor: set $VISUAL or $EDITOR, or install nvim, vim, nano or vi".to_string())
}

fn named(argv: Vec<String>, from: &str, host: &impl Host) -> Result<Program, String> {
    match argv.first() {
        Some(program) if host.on_path(program) => Ok(Program::Pane {
            argv,
            from: from.to_string(),
        }),
        Some(program) => Err(format!("{from} names `{program}`, which is not on PATH")),
        None => Err(format!("{from} names no program")),
    }
}

/// Everything an open does outside this process, injected so a test
/// records it instead of starting an editor or a browser.
pub(super) trait OpenIo: Host {
    fn float(&mut self, title: &str, cwd: &Path, command: &[String]) -> Result<(), String>;
    fn browse(&mut self, page: &Path) -> Result<(), String>;
}

/// One file of one commit, to open.
pub(super) struct Request<'a> {
    pub(super) repo: &'a Path,
    pub(super) sha: &'a CommitSha,
    pub(super) short: &'a str,
    pub(super) rel: &'a str,
    pub(super) overrides: &'a BTreeMap<String, Vec<String>>,
    /// Where copies and rendered pages are written. They are left
    /// there: a browser or editor opened separately reads them later.
    pub(super) scratch: &'a Path,
}

/// The revision a written file shows, in its directory and its name.
enum Rev<'a> {
    Worktree,
    Commit { sha: &'a CommitSha, short: &'a str },
}

impl Rev<'_> {
    fn dir(&self) -> &str {
        match self {
            Rev::Worktree => "worktree",
            Rev::Commit { sha, .. } => sha.as_str(),
        }
    }

    fn tag(&self) -> &str {
        match self {
            Rev::Worktree => "worktree",
            Rev::Commit { short, .. } => short,
        }
    }
}

/// Where `rel` at `rev` is written under `scratch`, with `suffix` after
/// its own extension: `<rev dir>/<rel's dirs>/<stem>@<rev>.<ext><suffix>`.
///
/// The full path under a directory per revision is what keeps two files
/// apart; the revision in the NAME is what the person sees in a title
/// bar or a tab, so it is never mistaken for the live file.
fn written_path(scratch: &Path, rev: &Rev<'_>, rel: &Path, suffix: &str) -> PathBuf {
    let stem = rel.file_stem().unwrap_or_default().to_string_lossy();
    let ext = rel
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let name = format!("{stem}@{}{ext}{suffix}", rev.tag());
    let dir = scratch.join(rev.dir());
    match rel.parent() {
        Some(parent) => dir.join(parent).join(name),
        None => dir.join(name),
    }
}

/// Write `bytes` to `path` whole, replacing what is there by a rename so
/// a reader never sees half of it.
fn write_whole(path: &Path, bytes: &[u8], read_only: bool) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let fail = |e: &dyn std::fmt::Display| format!("cannot write {}: {e}", path.display());
    let dir = path.parent().ok_or_else(|| fail(&"no directory"))?;
    std::fs::create_dir_all(dir).map_err(|e| fail(&e))?;
    let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(|e| fail(&e))?;
    staged.write_all(bytes).map_err(|e| fail(&e))?;
    let mode = if read_only { 0o444 } else { 0o644 };
    staged
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(|e| fail(&e))?;
    staged.persist(path).map_err(|e| fail(&e.error))?;
    Ok(())
}

/// A standalone page for `markdown`. The body is
/// [`crate::cli::html::render_markdown`]'s, which shows raw HTML as text
/// and drops unsafe link targets; the policy forbids scripts on top.
fn markdown_page(title: &str, markdown: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\"><head>\n<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
         style-src 'unsafe-inline'; img-src https: data:\">\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
         <title>{}</title>\n<style>{PAGE_STYLE}</style>\n</head>\n<body>\n<main>\n{}</main>\n\
         </body></html>\n",
        crate::cli::html::esc(title),
        crate::cli::html::render_markdown(markdown),
    )
}

const PAGE_STYLE: &str = "body{font:16px/1.55 system-ui,sans-serif;margin:0;padding:2rem 1rem}\
main{max-width:46rem;margin:0 auto}pre{overflow-x:auto;padding:.75rem;background:#8881}\
code{font-family:ui-monospace,monospace}table{border-collapse:collapse}\
td,th{border:1px solid #8886;padding:.25rem .5rem}";

/// Open `req`'s file: choose the program, find the bytes, and hand them
/// over. `Ok` is the status line saying what was opened in what; `Err`
/// is the one-line reason nothing was.
pub(super) fn open(req: &Request<'_>, io: &mut impl OpenIo) -> Result<String, String> {
    let Request {
        repo,
        sha,
        short,
        rel,
        overrides,
        scratch,
    } = *req;
    let program = choose(rel, overrides, io)?;
    let rel_path = beneath(rel).ok_or_else(|| format!("{rel}: not a path inside the repo"))?;
    let (path, rev) = match resolve_worktree(repo, rel).map_err(|e| e.to_string())? {
        Worktree::Live(path) => (path, Rev::Worktree),
        Worktree::Missing => {
            let bytes = crate::git_io::commit_file_at(repo, sha, rel)
                .map_err(|e| format!("{rel}: cannot read {short}'s version: {e}"))?
                .ok_or_else(|| {
                    format!(
                        "{rel} is gone from the worktree and {short} deleted it: \
                         there is no version of it in {short} to open"
                    )
                })?;
            let rev = Rev::Commit { sha, short };
            let copy = written_path(scratch, &rev, rel_path, "");
            write_whole(&copy, &bytes, true)?;
            (copy, rev)
        }
    };
    let shown = match rev {
        Rev::Worktree => rel.to_string(),
        Rev::Commit { short, .. } => {
            format!("{rel} as of {short} (gone from the worktree; a read-only copy)")
        }
    };
    match program {
        Program::Pane { mut argv, from } => {
            let name = Path::new(&argv[0])
                .file_name()
                .map_or_else(|| argv[0].clone(), |n| n.to_string_lossy().into_owned());
            let title = path
                .file_name()
                .map_or_else(|| rel.to_string(), |n| n.to_string_lossy().into_owned());
            argv.push(path.to_string_lossy().into_owned());
            io.float(&title, repo, &argv)
                .map_err(|why| format!("{rel}: no pane opened: {why}"))?;
            Ok(format!("opened {shown} in {name} ({from})"))
        }
        Program::Browser => {
            let markdown = std::fs::read(&path).map_err(|e| format!("{rel}: {e}"))?;
            let page = written_path(scratch, &rev, rel_path, ".html");
            let title = format!("{rel} @ {}", rev.tag());
            write_whole(
                &page,
                markdown_page(&title, &String::from_utf8_lossy(&markdown)).as_bytes(),
                false,
            )?;
            io.browse(&page)
                .map_err(|why| format!("{rel}: the browser did not open: {why}"))?;
            Ok(format!(
                "opened {shown} in the browser (no glow or mdcat on PATH), rendered to {}",
                page.display()
            ))
        }
    }
}

/// The machine itself: the environment, `PATH`, this TUI's zellij
/// session and the platform's opener.
pub(super) struct Machine;

impl Host for Machine {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn on_path(&self, program: &str) -> bool {
        if program.contains('/') {
            use std::os::unix::fs::PermissionsExt;
            return std::fs::metadata(program)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        }
        which::which(program).is_ok()
    }
}

impl OpenIo for Machine {
    fn float(&mut self, title: &str, cwd: &Path, command: &[String]) -> Result<(), String> {
        super::zellij::open_floating(title, cwd, command)
    }

    fn browse(&mut self, page: &Path) -> Result<(), String> {
        let opener = crate::cli::html::opener().map_err(|e| e.to_string())?;
        let shown = opener.get_program().to_string_lossy().into_owned();
        crate::proc_run::start(opener.arg(page).group(crate::proc_run::Group::New))
            .map(crate::proc_run::Managed::detach)
            .map_err(|e| format!("{shown}: {e}"))
    }
}

/// Where this repo's opened copies and pages live: its corner of the
/// runtime directory, outside the worktree.
pub(super) fn scratch_dir(repo: &Path) -> Result<PathBuf, String> {
    crate::cli::monitor::ensure_runtime_dir()?;
    Ok(crate::cli::monitor::runtime_path(repo, "open"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine described by the test: its environment, what is on its
    /// `PATH`, and a record of every pane and browser it was asked for.
    #[derive(Default)]
    struct Fake {
        vars: BTreeMap<&'static str, String>,
        path: Vec<&'static str>,
        floated: Vec<(String, PathBuf, Vec<String>)>,
        browsed: Vec<PathBuf>,
        no_zellij: Option<String>,
    }

    impl Fake {
        fn with(path: &[&'static str], vars: &[(&'static str, &str)]) -> Self {
            Self {
                path: path.to_vec(),
                vars: vars.iter().map(|(k, v)| (*k, v.to_string())).collect(),
                ..Self::default()
            }
        }
    }

    impl Host for Fake {
        fn var(&self, name: &str) -> Option<String> {
            self.vars.get(name).cloned()
        }
        fn on_path(&self, program: &str) -> bool {
            self.path.contains(&program)
        }
    }

    impl OpenIo for Fake {
        fn float(&mut self, title: &str, cwd: &Path, command: &[String]) -> Result<(), String> {
            if let Some(why) = &self.no_zellij {
                return Err(why.clone());
            }
            self.floated
                .push((title.to_string(), cwd.to_path_buf(), command.to_vec()));
            Ok(())
        }
        fn browse(&mut self, page: &Path) -> Result<(), String> {
            self.browsed.push(page.to_path_buf());
            Ok(())
        }
    }

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn pane(words: &[&str], from: &str) -> Program {
        Program::Pane {
            argv: argv(words),
            from: from.to_string(),
        }
    }

    fn no_overrides() -> BTreeMap<String, Vec<String>> {
        BTreeMap::new()
    }

    #[test]
    fn an_editor_comes_from_visual_then_editor_then_path() {
        let all = ["nvim", "vim", "nano", "vi", "ed", "hx"];
        let choose_rs = |host: &Fake| choose("src/a.rs", &no_overrides(), host);
        assert_eq!(
            choose_rs(&Fake::with(&all, &[("VISUAL", "hx"), ("EDITOR", "ed")])),
            Ok(pane(&["hx"], "$VISUAL"))
        );
        assert_eq!(
            choose_rs(&Fake::with(&all, &[("VISUAL", "  "), ("EDITOR", "ed")])),
            Ok(pane(&["ed"], "$EDITOR")),
            "a blank $VISUAL is unset"
        );
        assert_eq!(
            choose_rs(&Fake::with(&all, &[])),
            Ok(pane(&["nvim"], "PATH"))
        );
        assert_eq!(
            choose_rs(&Fake::with(&["nano", "vi"], &[])),
            Ok(pane(&["nano"], "PATH"))
        );
        assert_eq!(
            choose_rs(&Fake::with(&["vi"], &[])),
            Ok(pane(&["vi"], "PATH"))
        );
    }

    /// `$EDITOR` is a word list, as git reads it: quotes group words and
    /// nothing in it is run by a shell.
    #[test]
    fn editor_text_is_split_into_words_never_run_by_a_shell() {
        let host = Fake::with(
            &["my-ed"],
            &[("EDITOR", r#"my-ed --flag "a b" 'c;d' $HOME"#)],
        );
        assert_eq!(
            choose("a.rs", &no_overrides(), &host),
            Ok(pane(&["my-ed", "--flag", "a b", "c;d", "$HOME"], "$EDITOR"))
        );
        let host = Fake::with(&["my-ed"], &[("EDITOR", r#"my-ed "unterminated"#)]);
        let err = choose("a.rs", &no_overrides(), &host).unwrap_err();
        assert!(err.contains("$EDITOR is not a word list"), "{err}");
    }

    /// A program the person named that is not installed is said, never
    /// swapped for another; with nothing named and nothing found, the
    /// reason says what to set.
    #[test]
    fn a_missing_program_is_a_reason_not_a_fallback() {
        let host = Fake::with(&["nvim"], &[("VISUAL", "subl -w")]);
        let err = choose("a.rs", &no_overrides(), &host).unwrap_err();
        assert_eq!(err, "$VISUAL names `subl`, which is not on PATH");

        let overrides = BTreeMap::from([("rs".to_string(), argv(&["zed"]))]);
        let err = choose("a.rs", &overrides, &Fake::with(&["nvim"], &[])).unwrap_err();
        assert_eq!(err, "open.rs names `zed`, which is not on PATH");

        let err = choose("a.rs", &no_overrides(), &Fake::with(&[], &[])).unwrap_err();
        assert!(err.contains("set $VISUAL or $EDITOR"), "{err}");
    }

    /// Markdown goes to something that renders it, and only the person's
    /// own `open.md` sends it to a plain editor.
    #[test]
    fn markdown_is_rendered_unless_the_config_says_otherwise() {
        let editor = [("EDITOR", "nvim"), ("VISUAL", "nvim")];
        let md = |path: &[&'static str], overrides: &BTreeMap<String, Vec<String>>| {
            choose("docs/README.MD", overrides, &Fake::with(path, &editor))
        };
        let none = no_overrides();
        assert_eq!(
            md(&["nvim", "glow", "mdcat"], &none),
            Ok(pane(&["glow", "-p"], "PATH"))
        );
        assert_eq!(
            md(&["nvim", "mdcat"], &none),
            Ok(pane(&["mdcat", "--paging"], "PATH"))
        );
        assert_eq!(md(&["nvim"], &none), Ok(Program::Browser));
        assert_eq!(
            choose(
                "x.markdown",
                &none,
                &Fake::with(&["nvim"], &[("EDITOR", "nvim")])
            ),
            Ok(Program::Browser)
        );
        let own = BTreeMap::from([("md".to_string(), argv(&["nvim", "-R"]))]);
        assert_eq!(
            md(&["nvim", "glow"], &own),
            Ok(pane(&["nvim", "-R"], "open.md"))
        );
    }

    #[test]
    fn a_configured_program_outranks_the_environment() {
        let overrides = BTreeMap::from([("rs".to_string(), argv(&["hx", "--vsplit"]))]);
        let host = Fake::with(&["hx", "nvim"], &[("VISUAL", "nvim")]);
        assert_eq!(
            choose("src/Lib.RS", &overrides, &host),
            Ok(pane(&["hx", "--vsplit"], "open.rs"))
        );
        assert_eq!(
            choose("Makefile", &overrides, &host),
            Ok(pane(&["nvim"], "$VISUAL")),
            "no extension, no override"
        );
    }

    /// The files every opening test reads, written into `p`.
    fn write_files(p: &Path) {
        for (rel, body) in [
            ("src/a b.rs", "fn a() {}\n"),
            ("gone.rs", "fn gone() {}\n"),
            ("doomed.rs", "fn doomed() {}\n"),
            (
                "docs/my notes.md",
                "# Notes\n\n<script>alert(1)</script>\n\n[x](javascript:alert(1))\n",
            ),
        ] {
            std::fs::create_dir_all(p.join(rel).parent().unwrap()).unwrap();
            std::fs::write(p.join(rel), body).unwrap();
        }
    }

    /// The files of [`write_files`] with no repository: enough for what
    /// is decided before git is read.
    fn worktree_only() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        write_files(dir.path());
        dir
    }

    /// A repo whose first commit adds every file the tests open, and
    /// whose second deletes `doomed.rs`; `gone.rs` is then deleted from
    /// the worktree only.
    struct Fixture {
        repo: tempfile::TempDir,
        scratch: tempfile::TempDir,
        added: CommitSha,
        deleted: CommitSha,
    }

    impl Fixture {
        fn new() -> Self {
            use crate::test_git;
            let repo = tempfile::TempDir::new().unwrap();
            let p = repo.path();
            test_git::init(p);
            write_files(p);
            let added = test_git::commit_files(
                p,
                &["src/a b.rs", "gone.rs", "doomed.rs", "docs/my notes.md"],
                "add",
            );
            std::fs::remove_file(p.join("doomed.rs")).unwrap();
            let deleted = test_git::commit_files(p, &["doomed.rs"], "delete");
            std::fs::remove_file(p.join("gone.rs")).unwrap();
            Self {
                repo,
                scratch: tempfile::TempDir::new().unwrap(),
                added: CommitSha::parse(&added).unwrap(),
                deleted: CommitSha::parse(&deleted).unwrap(),
            }
        }

        fn root(&self) -> PathBuf {
            std::fs::canonicalize(self.repo.path()).unwrap()
        }

        fn open(&self, sha: &CommitSha, rel: &str, io: &mut Fake) -> Result<String, String> {
            open(
                &Request {
                    repo: self.repo.path(),
                    sha,
                    short: &sha.as_str()[..7],
                    rel,
                    overrides: &no_overrides(),
                    scratch: self.scratch.path(),
                },
                io,
            )
        }

        fn scratch_is_empty(&self) -> bool {
            std::fs::read_dir(self.scratch.path())
                .unwrap()
                .next()
                .is_none()
        }
    }

    /// The live file opens in a floating pane named for it, from the
    /// repo, with its path one literal argument however many spaces it
    /// has, after the editor's own quoted words.
    #[test]
    fn a_live_file_opens_by_its_literal_path() {
        let fx = Fixture::new();
        let mut io = Fake::with(&["my-ed"], &[("EDITOR", r#"my-ed --title "my file""#)]);
        let said = fx.open(&fx.added, "src/a b.rs", &mut io).unwrap();
        assert_eq!(said, "opened src/a b.rs in my-ed ($EDITOR)");
        let real = fx.root().join("src/a b.rs");
        assert_eq!(
            io.floated,
            [(
                "a b.rs".to_string(),
                fx.repo.path().to_path_buf(),
                vec![
                    "my-ed".to_string(),
                    "--title".to_string(),
                    "my file".to_string(),
                    real.to_string_lossy().into_owned(),
                ],
            )]
        );
        assert!(fx.scratch_is_empty(), "the live file is not copied");
    }

    /// A file gone from the worktree opens as the commit's version: a
    /// read-only copy whose name keeps the extension and carries the
    /// commit, under a directory of the full sha.
    #[test]
    fn a_file_gone_from_the_worktree_opens_as_the_commits_copy() {
        let fx = Fixture::new();
        let short = &fx.added.as_str()[..7];
        let mut io = Fake::with(&["vi"], &[]);
        let said = fx.open(&fx.added, "gone.rs", &mut io).unwrap();
        assert!(said.contains(&format!("gone.rs as of {short}")), "{said}");
        assert!(said.contains("read-only copy"), "{said}");
        let copy = fx
            .scratch
            .path()
            .join(fx.added.as_str())
            .join(format!("gone@{short}.rs"));
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "fn gone() {}\n");
        assert!(std::fs::metadata(&copy).unwrap().permissions().readonly());
        let (title, _, command) = &io.floated[0];
        assert_eq!(title, &format!("gone@{short}.rs"));
        assert_eq!(
            command,
            &["vi".to_string(), copy.to_string_lossy().into_owned()]
        );

        // Opened again, the copy is replaced whole, read-only as it is.
        fx.open(&fx.added, "gone.rs", &mut io).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "fn gone() {}\n");
    }

    /// A commit that deleted the file has no version of it: that is
    /// said, and nothing is opened or written.
    #[test]
    fn a_file_the_commit_deleted_has_no_version_to_open() {
        let fx = Fixture::new();
        let mut io = Fake::with(&["vi"], &[]);
        let err = fx.open(&fx.deleted, "doomed.rs", &mut io).unwrap_err();
        let short = &fx.deleted.as_str()[..7];
        assert!(err.contains(&format!("{short} deleted it")), "{err}");
        assert!(io.floated.is_empty());
        assert!(fx.scratch_is_empty());
    }

    /// Markdown with no terminal renderer becomes a page for the
    /// browser, rendered by clank's own renderer, which shows raw HTML
    /// as text and drops a script link; no pane is opened.
    #[test]
    fn markdown_without_a_renderer_opens_as_a_page() {
        let fx = Fixture::new();
        let mut io = Fake::with(&["nvim"], &[("EDITOR", "nvim")]);
        let said = fx.open(&fx.added, "docs/my notes.md", &mut io).unwrap();
        assert!(said.contains("in the browser"), "{said}");
        assert!(io.floated.is_empty(), "no pane for the browser");
        let page = fx
            .scratch
            .path()
            .join("worktree/docs/my notes@worktree.md.html");
        assert_eq!(io.browsed, std::slice::from_ref(&page));
        let html = std::fs::read_to_string(&page).unwrap();
        assert!(html.contains("<h1>Notes</h1>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(!html.contains("<script>"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(html.contains("default-src 'none'"), "{html}");
    }

    #[test]
    fn no_program_opens_nothing_and_writes_nothing() {
        let fx = Fixture::new();
        let mut io = Fake::with(&[], &[]);
        let err = fx.open(&fx.added, "gone.rs", &mut io).unwrap_err();
        assert!(err.starts_with("no editor"), "{err}");
        assert!(io.floated.is_empty() && fx.scratch_is_empty());
    }

    /// Outside zellij the pane cannot open, and the status line says why.
    #[test]
    fn a_pane_zellij_refuses_is_a_reason() {
        let fx = Fixture::new();
        let mut io = Fake::with(&["vi"], &[]);
        io.no_zellij = Some("no zellij server is above this TUI".to_string());
        let err = fx.open(&fx.added, "src/a b.rs", &mut io).unwrap_err();
        assert_eq!(
            err,
            "src/a b.rs: no pane opened: no zellij server is above this TUI"
        );
    }

    /// A link that leads out of the repo is refused before anything
    /// opens, whether it is the file or a directory on its path; a link
    /// that stays inside opens what it points at.
    #[test]
    fn a_link_out_of_the_repo_is_refused() {
        let tree = worktree_only();
        let scratch = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.rs"), "secret\n").unwrap();
        let root = tree.path();
        std::fs::remove_file(root.join("gone.rs")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.rs"), root.join("gone.rs")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("src/out")).unwrap();
        std::os::unix::fs::symlink(root.join("src/a b.rs"), root.join("inside.rs")).unwrap();

        for rel in ["gone.rs", "src/out/secret.rs"] {
            assert!(
                matches!(resolve_worktree(root, rel), Err(Refused::Escapes(_))),
                "{rel}"
            );
            let mut io = Fake::with(&["vi"], &[]);
            let never_read = CommitSha::parse(&"0".repeat(40)).unwrap();
            let err = open(
                &Request {
                    repo: root,
                    sha: &never_read,
                    short: "0000000",
                    rel,
                    overrides: &no_overrides(),
                    scratch: scratch.path(),
                },
                &mut io,
            )
            .unwrap_err();
            assert!(err.contains("leads outside the repo"), "{err}");
            assert!(io.floated.is_empty(), "{rel}");
            assert!(std::fs::read_dir(scratch.path()).unwrap().next().is_none());
        }
        assert_eq!(
            resolve_worktree(root, "inside.rs"),
            Ok(Worktree::Live(
                std::fs::canonicalize(root).unwrap().join("src/a b.rs")
            ))
        );
    }

    /// The three cases a worktree path can be in are told apart: nothing
    /// there (the commit's version is shown), refused, and there but
    /// unreadable.
    #[test]
    fn a_worktree_path_is_missing_refused_or_unreadable() {
        let tree = worktree_only();
        let root = tree.path();
        std::fs::remove_file(root.join("gone.rs")).unwrap();
        assert_eq!(resolve_worktree(root, "gone.rs"), Ok(Worktree::Missing));
        assert_eq!(
            resolve_worktree(root, "src/a b.rs/under-a-file.rs"),
            Ok(Worktree::Missing)
        );
        std::os::unix::fs::symlink(root.join("nowhere.rs"), root.join("dangling.rs")).unwrap();
        assert_eq!(
            resolve_worktree(root, "dangling.rs"),
            Ok(Worktree::Missing),
            "a dangling link is followed nowhere"
        );
        for rel in ["../x.rs", "/etc/hosts", "src/../../x.rs", ""] {
            assert!(
                matches!(resolve_worktree(root, rel), Err(Refused::Escapes(_))),
                "{rel:?}"
            );
        }
        assert!(matches!(
            resolve_worktree(root, "src"),
            Err(Refused::Unreadable(_))
        ));
        let locked = root.join("locked.rs");
        std::fs::write(&locked, "x").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        if std::fs::File::open(&locked).is_err() {
            assert!(matches!(
                resolve_worktree(root, "locked.rs"),
                Err(Refused::Unreadable(_))
            ));
        }
    }

    #[allow(unsafe_code)]
    fn make_fifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a NUL-terminated path that outlives the call, and
        // mkfifo reads nothing else.
        let made = unsafe { libc::mkfifo(c.as_ptr(), 0o644) };
        assert_eq!(made, 0, "{}", std::io::Error::last_os_error());
    }

    /// A tracked path that is a named pipe now is refused as no file,
    /// without opening it: an open would wait for a writer and freeze the
    /// TUI the key was pressed in.
    #[test]
    fn a_named_pipe_is_refused_without_being_opened() {
        let tree = worktree_only();
        let root = tree.path();
        std::fs::remove_file(root.join("gone.rs")).unwrap();
        make_fifo(&root.join("gone.rs"));
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = root.to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(resolve_worktree(&dir, "gone.rs"));
        });
        let answer = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("resolving a named pipe returned at all");
        assert_eq!(
            answer,
            Err(Refused::Unreadable(
                "gone.rs is a named pipe now, not a file".to_string()
            ))
        );
    }
}
