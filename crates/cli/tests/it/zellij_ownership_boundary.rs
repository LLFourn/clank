//! Enforcement gate: panes have ONE owner.
//!
//! The status TUI's reconciler observes the roster and moves panes to
//! match. An action that also drove panes would be a second owner, and
//! the reconciler would destroy what it created — so `agent swap`,
//! `agent add` and friends are pure config writes and the pane work
//! follows from the roster. `open_zellij.rs` implements the pane
//! operations; `status_tui/zellij.rs` is the only caller, inside its
//! `PaneIo` impl.
//!
//! A runtime test cannot enforce this. `apply_swap` takes no `PaneIo`,
//! so asserting that a fake io stayed empty is tautological — it
//! watches a capability the action never had (codex on 5b8988f). The
//! real risk is code reaching AROUND the seam: spawning zellij
//! directly, or calling the pane helpers, both of which are reachable
//! crate-wide. That is a source-level property, so this is a
//! source-level gate.
//!
//! Test code is NOT exempt, and `crates/*/tests` IS scanned: a leaked
//! zellij server from a test once congested the machine, so a spawn
//! there is a bug too. This differs from `git_boundary`, where
//! fixtures may legitimately spawn `git`.
//!
//! The raw `$ZELLIJ` read is banned outside the owners for the same
//! reason as the spawn: it is the other way to make a zellij decision
//! without the owner knowing. `open_zellij::in_session` is the one
//! definition of "inside zellij" (zellij-is-the-workspace).
//!
//! Comments are not scanned, matching `zellij_cost_boundary` — a gate
//! that deletes the rationale for not calling something teaches
//! nothing.

use crate::common::{crates_dir, rs_files};

/// The ONE file that may start a `zellij` process or read `$ZELLIJ`.
const SPAWNER: &str = "cli/open_zellij.rs";

/// May CALL the pane-mutation helpers: the spawner that implements
/// them, the reconciler, and `clank close`. Neither caller is a spawner —
/// each reaches zellij only through the spawner's typed API
/// (zellij-is-the-workspace). `close` is not a second owner: it closes
/// panes only after it has ended the reconciler and seen its lease free,
/// so there is no owner left to race.
const MUTATION_CALLERS: &[&str] = &[SPAWNER, "cli/status_tui/zellij.rs", "cli/close.rs"];

/// Pane MUTATIONS. Reads (`snapshot_panes`, `agent_pane_pairs`,
/// `reviewers_are_stacked`, …) create no second owner. The Stop hook
/// has its own stricter boundary below: it cannot observe panes at all.
const PANE_MUTATIONS: &[&str] = &[
    "focus_pane",
    "add_reviewer_pane",
    "stack_reviewer_panes",
    "remove_reviewer_panes",
    "relocate_for_promote",
    "close_pane_checked",
    "open_floating_pane",
];

/// Whether a line starts a zellij process or reads its environment —
/// legal in the spawner only.
fn spawn_violation(line: &str) -> Option<String> {
    let code = line.split("//").next().unwrap_or("");
    if code.contains(r#"Command::new("zellij")"#) || code.contains(r#"Spec::new("zellij")"#) {
        return Some("raw `zellij` subprocess".to_string());
    }
    // "Am I inside zellij" has ONE definition, `open_zellij::
    // in_session`. A raw read elsewhere is a second one that can
    // drift from it — and it is how callers reached around the seam
    // to make zellij decisions the owner never saw
    // (zellij-is-the-workspace).
    if code.contains(r#"var_os("ZELLIJ")"#) || code.contains(r#"var("ZELLIJ")"#) {
        return Some("raw `$ZELLIJ` read".to_string());
    }
    session_name_read(code)
}

/// Whether a line reads the inherited session name — banned EVERYWHERE,
/// the spawner included. zellij sets it once, at a pane's spawn, so a
/// renamed session, or one missing from zellij's index, leaves every pane
/// holding a name zellij no longer answers to. A session is found from the
/// process's own ancestry (`zellij_endpoint`).
fn session_name_read(code: &str) -> Option<String> {
    ["var", "var_os"]
        .iter()
        .any(|f| code.contains(&format!(r#"{f}("ZELLIJ_SESSION_NAME")"#)))
        .then(|| "read of the inherited `$ZELLIJ_SESSION_NAME`".to_string())
}

/// Whether a line calls a pane MUTATION — legal in the spawner and
/// the reconciler only.
fn mutation_violation(line: &str) -> Option<String> {
    let code = line.split("//").next().unwrap_or("");
    PANE_MUTATIONS
        .iter()
        .find(|op| code.contains(*op))
        .map(|op| format!("pane mutation `{op}`"))
}

/// What (if anything) a line illegally names, for a file that is
/// neither spawner nor reconciler.
fn line_violation(line: &str) -> Option<String> {
    spawn_violation(line).or_else(|| mutation_violation(line))
}

/// An enforcement gate has to name what it bans, as data.
fn is_gate(path: &str) -> bool {
    path.ends_with("_boundary.rs")
}

#[test]
fn only_the_pane_io_modules_operate_on_panes() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir())
        .expect("read crates/")
        .flatten()
    {
        for sub in ["src", "tests"] {
            let dir = entry.path().join(sub);
            if dir.is_dir() {
                rs_files(&dir, &mut files);
            }
        }
    }
    assert!(!files.is_empty(), "scanned no source files");
    let scanned_tests = files
        .iter()
        .any(|f| f.to_string_lossy().contains("/tests/"));
    assert!(scanned_tests, "the tests/ tree must be in scope");

    let mut violations: Vec<String> = Vec::new();
    for f in &files {
        let unix = f.to_string_lossy().replace('\\', "/");
        if is_gate(&unix) {
            continue;
        }
        if unix.ends_with(SPAWNER) {
            let body = std::fs::read_to_string(f).unwrap_or_default();
            for (i, line) in body.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                if let Some(what) = session_name_read(code) {
                    violations.push(format!("{}:{} — {what}", f.display(), i + 1));
                }
            }
            continue;
        }
        // The reconciler may mutate panes but may not spawn: its only
        // route to zellij is the spawner's typed API.
        let check: fn(&str) -> Option<String> =
            if MUTATION_CALLERS.iter().any(|o| unix.ends_with(o)) {
                spawn_violation
            } else {
                line_violation
            };
        let body = std::fs::read_to_string(f).unwrap_or_default();
        for (i, line) in body.lines().enumerate() {
            if let Some(what) = check(line) {
                violations.push(format!("{}:{} — {what}", f.display(), i + 1));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "pane operation(s) outside the pane-IO modules ({} site(s)). \
         Panes have ONE owner: the status TUI reconciler, driven by the \
         roster. An action that opens, closes, moves or focuses a pane \
         directly races that reconciler, which will then undo it. Write \
         the roster and let convergence follow:\n  {}",
        violations.len(),
        violations.join("\n  ")
    );
}

/// The gate's own scanner, on synthetic input — the first draft of this
/// file latched on the first `#[cfg(test)]` and silently skipped every
/// line after it, passing while scanning almost nothing.
#[test]
fn scanner_catches_both_ways_around_the_seam() {
    assert!(
        line_violation(r#"    let _ = std::process::Command::new("zellij").arg("action");"#)
            .is_some(),
        "a raw spawn is a violation"
    );
    assert!(
        line_violation(r#"    let _ = proc_run::Spec::new("zellij").arg("action");"#).is_some(),
        "so is one built through the process layer"
    );
    assert!(
        line_violation("    crate::cli::open_zellij::add_reviewer_pane(repo, label);").is_some(),
        "calling the helper reaches around the seam just as effectively"
    );
    assert!(
        line_violation(r#"    // we deliberately do NOT Command::new("zellij") here"#).is_none(),
        "rationale in a comment is not a call"
    );
    assert!(
        line_violation(r#"    let inside = std::env::var_os("ZELLIJ").is_some();"#).is_some(),
        "a raw $ZELLIJ read is the third way around the seam"
    );
    assert!(
        line_violation("    let inside = open_zellij::in_session();").is_none(),
        "asking the owner is the sanctioned form"
    );
    assert!(
        line_violation("    let panes = open_zellij::snapshot_panes();").is_none(),
        "reading panes creates no second owner"
    );
    assert!(
        line_violation(r#"    let s = std::env::var("ZELLIJ_SESSION_NAME").ok();"#).is_some(),
        "the inherited session name addresses nothing"
    );
    assert!(
        session_name_read(r#"    std::env::var_os("ZELLIJ_SESSION_NAME")"#).is_some(),
        "in the spawner too"
    );
    assert!(
        session_name_read(r#"        .env_remove("ZELLIJ_SESSION_NAME")"#).is_none(),
        "keeping it from a client is not a read"
    );
    assert!(is_gate("crates/cli/tests/zellij_ownership_boundary.rs"));
    assert!(!is_gate("crates/cli/src/cli/status_tui/mod.rs"));
}

/// The Stop hook is core turn handling. Pane identity and lifetime
/// belong to the TUI's Zellij layer, including test helpers and
/// comments that might otherwise invite a new hook-side check.
#[test]
fn stop_hook_has_no_zellij_or_pane_dependency() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/cli/stop_hook.rs");
    let source = std::fs::read_to_string(path).expect("read Stop hook source");
    let lower = source.to_ascii_lowercase();
    for forbidden in ["zellij", "pane"] {
        assert!(
            !lower.contains(forbidden),
            "Stop hook source must not name {forbidden}; keep pane observation in the TUI",
        );
    }
}

/// The ONLY files that may name the raw terminal transports: the spawner
/// that implements them, and the write boundary that holds the pane lock,
/// applies the admission rule and owns the user-command writer.
const TRANSPORT_OWNERS: &[&str] = &[SPAWNER, "cli/pane_input.rs"];

/// Whether a line names a raw terminal transport.
fn transport_violation(line: &str) -> Option<String> {
    let code = line.split("//").next().unwrap_or("");
    code.contains("write_pane_action")
        .then(|| "raw terminal transport `write_pane_action*`".to_string())
}

/// Every pane write crosses `pane_input`: a caller that reached the raw
/// transport directly would skip the pane lock, the admission rule that
/// keeps ordinary text out of a harness's shell mode, and the shell-mode
/// reading.
#[test]
fn only_the_write_boundary_names_the_raw_transports() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir())
        .expect("read crates/")
        .flatten()
    {
        for sub in ["src", "tests"] {
            let dir = entry.path().join(sub);
            if dir.is_dir() {
                rs_files(&dir, &mut files);
            }
        }
    }
    let mut owners_named = 0;
    let mut violations = Vec::new();
    for f in &files {
        let unix = f.to_string_lossy().replace('\\', "/");
        let body = std::fs::read_to_string(f).unwrap_or_default();
        if TRANSPORT_OWNERS.iter().any(|o| unix.ends_with(o)) {
            owners_named += usize::from(body.lines().any(|l| transport_violation(l).is_some()));
            continue;
        }
        if is_gate(&unix) {
            continue;
        }
        for (i, line) in body.lines().enumerate() {
            if let Some(what) = transport_violation(line) {
                violations.push(format!("{}:{} — {what}", f.display(), i + 1));
            }
        }
    }
    assert_eq!(owners_named, 2, "both owners still name the transport");
    assert!(
        violations.is_empty(),
        "raw terminal transport named outside open_zellij.rs and pane_input.rs:\n  {}",
        violations.join("\n  ")
    );
    assert!(
        transport_violation("    open_zellij::write_pane_action_classified(s, p, &a)").is_some()
    );
    assert!(transport_violation("    // not write_pane_action here").is_none());
}
