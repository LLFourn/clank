//! An agent's loop: `.clank/agents/<label>/LOOP.md`. The file existing is
//! the loop running, and its text is the instruction the agent is woken
//! with at every yield that owes nothing else. Nothing else records that a
//! loop runs or that one ran.

use std::path::{Path, PathBuf};

use anyhow::Context;
use clank_core::ids::AgentLabel;

pub(crate) const FILE: &str = "LOOP.md";

fn agent_dir(repo: &Path, label: &AgentLabel) -> PathBuf {
    crate::agent_store::agents_root(repo).join(label.as_str())
}

pub(crate) fn path(repo: &Path, label: &AgentLabel) -> PathBuf {
    agent_dir(repo, label).join(FILE)
}

/// The running loop's instruction, or `None` when `label` runs none.
pub(crate) fn read(repo: &Path, label: &AgentLabel) -> anyhow::Result<Option<String>> {
    let path = path(repo, label);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading `{}`", path.display())),
    }
}

/// The line status shows of an instruction.
pub(crate) fn first_line(instruction: &str) -> String {
    let line = instruction
        .lines()
        .map(|l| l.trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    crate::cli::wait::one_line(line, 120)
}

/// The first line of `label`'s running loop, for status; `None` when it
/// runs none.
pub(crate) fn shown(repo: &Path, label: &AgentLabel) -> Option<String> {
    read(repo, label).ok().flatten().map(|i| first_line(&i))
}

/// Start `label`'s loop with `instruction`. A running loop is replaced
/// only when `replace` says so.
///
/// Every change of an agent's loop holds the agent's lock from its check
/// to its write, so two of them cannot both find no loop running, and an
/// end removes exactly the loop it read. Readers take no lock: the file is
/// renamed into place whole.
pub(crate) fn set(
    repo: &Path,
    label: &AgentLabel,
    instruction: &str,
    replace: bool,
) -> anyhow::Result<()> {
    use std::io::Write as _;
    let permit = crate::upgrade::writing()?;
    anyhow::ensure!(
        !instruction.trim().is_empty(),
        "a loop needs an instruction"
    );
    let dir = agent_dir(repo, label);
    crate::agent_store::state::transact(&dir, &permit, |_| {
        let path = dir.join(FILE);
        if !replace && path.exists() {
            anyhow::bail!(
                "`{label}` already runs a loop (`{}`); pass --replace to overwrite it, or \
                 `clank loop end` it first",
                path.display()
            );
        }
        let mut tmp = tempfile::Builder::new()
            .prefix(".LOOP-")
            .suffix(".md.tmp")
            .tempfile_in(&dir)
            .with_context(|| format!("writing in `{}`", dir.display()))?;
        tmp.write_all(instruction.as_bytes())?;
        tmp.persist(&path)
            .map_err(|e| e.error)
            .with_context(|| format!("writing `{}`", path.display()))?;
        Ok(())
    })
}

/// End `label`'s loop. The instruction it ran.
pub(crate) fn end(repo: &Path, label: &AgentLabel) -> anyhow::Result<String> {
    let permit = crate::upgrade::writing()?;
    let dir = agent_dir(repo, label);
    crate::agent_store::state::transact(&dir, &permit, |_| {
        let Some(instruction) = read(repo, label)? else {
            anyhow::bail!("`{label}` runs no loop");
        };
        let path = dir.join(FILE);
        std::fs::remove_file(&path).with_context(|| format!("removing `{}`", path.display()))?;
        Ok(instruction)
    })
}

/// What `clank loop end` confirms, naming the reason its agent gave; an
/// error when it gave none.
fn ended_message(label: &AgentLabel, reason: &str) -> anyhow::Result<String> {
    let reason = reason.trim();
    anyhow::ensure!(
        !reason.is_empty(),
        "say why the loop ends: -m \"<condition met>\""
    );
    Ok(format!("`{label}`'s loop ended: {reason}"))
}

fn target(repo: &Path, agent: Option<&str>) -> anyhow::Result<AgentLabel> {
    let label = match agent {
        Some(raw) => {
            AgentLabel::parse(raw).map_err(|e| anyhow::anyhow!("invalid --agent `{raw}`: {e}"))?
        }
        None => crate::agent_env::resolve_identity_from_env(repo)?,
    };
    crate::agent_store::resolve_role(repo, &label)?;
    Ok(label)
}

/// The instruction `set` was given: `-m`, or `.clank/drafts/<name>.md`,
/// which it consumes.
fn instruction(
    repo: &Path,
    args: &super::LoopSetArgs,
) -> anyhow::Result<(String, Option<PathBuf>)> {
    match (&args.message, &args.name) {
        (Some(text), None) => Ok((text.clone(), None)),
        (None, Some(name)) => {
            let draft = crate::cli::queue::draft_path(repo, name)?;
            let text = std::fs::read_to_string(&draft).with_context(|| {
                format!(
                    "no loop instruction: write `{}` or pass -m \"<instruction>\"",
                    draft.display()
                )
            })?;
            Ok((text, Some(draft)))
        }
        _ => anyhow::bail!("give the instruction with -m or as a drafts name, not both"),
    }
}

pub async fn run(args: super::LoopArgs) -> anyhow::Result<()> {
    use super::LoopCmd;
    let repo = crate::cli::resolve_repo(args.repo.as_deref())?;
    match args.command {
        LoopCmd::Set(a) => {
            let _permit = crate::upgrade::writing()?;
            let label = target(&repo, a.agent.as_deref())?;
            let (text, draft) = instruction(&repo, &a)?;
            set(&repo, &label, &text, a.replace)?;
            if let Some(draft) = draft
                && let Err(e) = std::fs::remove_file(&draft)
            {
                eprintln!("note: could not remove `{}`: {e}", draft.display());
            }
            println!(
                "`{label}` now runs a loop: {}\nIt is woken with it whenever its role owes \
                 nothing else, until it is ended (`clank loop end --agent {label} -m \"<why>\"`).",
                first_line(&text)
            );
        }
        LoopCmd::Show(a) => {
            let label = target(&repo, a.agent.as_deref())?;
            match read(&repo, &label)? {
                Some(text) => print!("{text}"),
                None => println!("`{label}` runs no loop."),
            }
        }
        LoopCmd::End(a) => {
            let label = target(&repo, a.agent.as_deref())?;
            let confirmation = ended_message(&label, &a.message)?;
            end(&repo, &label)?;
            println!("{confirmation}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "agent_loop_tests.rs"]
mod tests;
