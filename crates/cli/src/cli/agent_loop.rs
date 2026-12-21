//! An agent's loop: `.clank/agents/<label>/LOOP.md`. The file existing is
//! the loop running, and its text is the instruction the agent is woken
//! with at every yield that owes nothing else. Nothing else records that a
//! loop runs; the last `clank loop end` is kept only so status can say why
//! a loop stopped.

use std::path::{Path, PathBuf};

use anyhow::Context;
use clank_core::ids::AgentLabel;

use crate::agent_store::state::Kept;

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

/// A loop `clank loop end` stopped, and the condition its agent said was
/// met.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Ended {
    pub(crate) instruction: String,
    pub(crate) reason: String,
    /// Unix seconds.
    pub(crate) at: u64,
}

/// What status shows of an agent's loop.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Shown {
    /// The running loop's first line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) running: Option<String>,
    /// The last loop ended, while none runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ended: Option<Ended>,
}

impl Shown {
    pub(crate) fn of(repo: &Path, label: &AgentLabel) -> Self {
        if let Ok(Some(instruction)) = read(repo, label) {
            return Shown {
                running: Some(first_line(&instruction)),
                ended: None,
            };
        }
        let ended = crate::agent_store::state::State::load(&agent_dir(repo, label))
            .ok()
            .and_then(|s| s.kept::<Ended>(Kept::LoopEnded).ok().flatten());
        Shown {
            running: None,
            ended,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.running.is_none() && self.ended.is_none()
    }
}

/// Start `label`'s loop with `instruction`. A running loop is replaced
/// only when `replace` says so.
///
/// Every change of an agent's loop holds the agent's lock from its check
/// to its history, so two of them cannot both find no loop running, and an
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
    crate::agent_store::state::transact(&dir, &permit, |txn| {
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
        txn.keep::<Ended>(Kept::LoopEnded, None)
    })
}

/// End `label`'s loop, keeping `reason` for status. The instruction it
/// ran.
pub(crate) fn end(
    repo: &Path,
    label: &AgentLabel,
    reason: &str,
    now: u64,
) -> anyhow::Result<String> {
    let permit = crate::upgrade::writing()?;
    let dir = agent_dir(repo, label);
    crate::agent_store::state::transact(&dir, &permit, |txn| {
        let Some(instruction) = read(repo, label)? else {
            anyhow::bail!("`{label}` runs no loop");
        };
        let path = dir.join(FILE);
        std::fs::remove_file(&path).with_context(|| format!("removing `{}`", path.display()))?;
        let ended = Ended {
            instruction: first_line(&instruction),
            reason: reason.to_string(),
            at: now,
        };
        txn.keep(Kept::LoopEnded, Some(&ended))?;
        Ok(instruction)
    })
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
                "`{label}` now runs a loop: {}\nIt replaces the role's work until it is ended \
                 (`clank loop end --agent {label} -m \"<why>\"`).",
                first_line(&text)
            );
        }
        LoopCmd::Show(a) => {
            let label = target(&repo, a.agent.as_deref())?;
            match read(&repo, &label)? {
                Some(text) => print!("{text}"),
                None => {
                    let shown = Shown::of(&repo, &label);
                    match shown.ended {
                        Some(e) => println!(
                            "`{label}` runs no loop. The last one, \"{}\", ended: {}",
                            e.instruction, e.reason
                        ),
                        None => println!("`{label}` runs no loop."),
                    }
                }
            }
        }
        LoopCmd::End(a) => {
            let label = target(&repo, a.agent.as_deref())?;
            let reason = a.message.trim();
            anyhow::ensure!(
                !reason.is_empty(),
                "say why the loop ends: -m \"<condition met>\""
            );
            let ended = end(&repo, &label, reason, crate::cli::github::log::now_epoch())?;
            println!(
                "`{label}`'s loop ended: {}\nIts role's work resumes.",
                first_line(&ended)
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "agent_loop_tests.rs"]
mod tests;
