//! Whether an agent's start took, and when it did not, why.
//!
//! A start ([`crate::agent_store::StartAttempt`]) is over when its own
//! session checks in. A launch that failed records its error at once; one
//! still standing past its window failed too, and what it failed of is read
//! from what that start left behind, never from the silence alone.
//!
//! Evidence is this start's only when something ties it to the start: the
//! session it resumes, by its id, or the record Claude keeps of each
//! running process (`<store>/sessions/<pid>.json`: its pid, session, cwd
//! and start time), for the pid the start became. A session of the same
//! repo that merely changed meanwhile could be anyone's, so it is named as
//! a candidate and the cause is left unknown. Only the stores the store
//! variable's three readings select are looked in: the expected one, the
//! tool's default under HOME (an override the tool did not take), and the
//! working directory (an empty variable read as a relative path, as Claude
//! Code 2.1.353 did).
//!
//! Every reader judges the same stored start: status shows it, an
//! attending parent is told it once, and nothing here writes.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use clank_core::vocab::Tool;
use time::OffsetDateTime;

use crate::agent_store::StartAttempt;

/// Where a start stands at a moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Inside its window: its check-in may still come.
    Pending { due: OffsetDateTime },
    /// Its launch failed, or its window passed without a check-in.
    Failed(Diagnosis),
}

/// Why a start failed, by the evidence it left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Diagnosis {
    pub(crate) cause: Cause,
    /// The cause and its evidence, in a sentence.
    pub(crate) said: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cause {
    /// Its exec failed, with this error.
    LaunchFailed(String),
    /// It was asked for, and no `clank agent start` ran for it.
    NeverLaunched,
    /// The tool kept this start's session in a store other than the one
    /// clank expected and set up.
    WrongStore {
        found: PathBuf,
    },
    /// The tool kept this start's session in the expected store, and no
    /// check-in came from it.
    NoCheckIn {
        session: PathBuf,
    },
    /// Its process is gone, and nothing it left was found.
    Exited,
    Unknown,
}

/// `attempt` at `now`. `None` when its record's times cannot be read,
/// which is evidence of nothing.
pub(crate) fn judge(attempt: &StartAttempt, now: OffsetDateTime) -> Option<Outcome> {
    if let Some(error) = &attempt.failed {
        return Some(Outcome::Failed(Diagnosis {
            cause: Cause::LaunchFailed(error.clone()),
            said: format!("its launch failed: {error}"),
        }));
    }
    let (at, due) = attempt.window()?;
    if now < due {
        return Some(Outcome::Pending { due });
    }
    Some(Outcome::Failed(diagnose(attempt, at)))
}

/// When `attempt` falls due, while that is still ahead of `now` and its
/// launch has not failed: when a reader waiting to see it judged must look
/// again.
pub(crate) fn due_ahead(attempt: &StartAttempt, now: OffsetDateTime) -> Option<SystemTime> {
    let (_, due) = attempt.window()?;
    (attempt.failed.is_none() && now < due).then(|| SystemTime::from(due))
}

fn diagnose(attempt: &StartAttempt, at: OffsetDateTime) -> Diagnosis {
    let asked = at
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| attempt.at.clone());
    let Some(process) = &attempt.process else {
        return Diagnosis {
            cause: Cause::NeverLaunched,
            said: format!(
                "no `clank agent start` ran for it since it was asked for at {asked}: its pane \
                 never opened, or failed before launching"
            ),
        };
    };
    let since = whole_second(SystemTime::from(at));
    let expected = attempt.store.as_deref();
    if let Some(owned) = owned(attempt, process, since) {
        let in_expected = expected.is_some_and(|e| same_dir(e, &owned.store));
        if !in_expected {
            return Diagnosis {
                cause: Cause::WrongStore {
                    found: owned.store.clone(),
                },
                said: format!(
                    "{} in {}, not in {}, the store clank set up for it: {} chose another \
                     config directory, so clank's hooks never ran there",
                    owned.shown,
                    owned.store.display(),
                    store_shown(expected),
                    attempt.tool.as_str(),
                ),
            };
        }
        let hooks = match expected.and_then(session_start_hooked) {
            Some(true) => {
                "; that store has clank's SessionStart hook, so it ran and bound nothing, \
                 or failed"
            }
            Some(false) => "; that store has no clank SessionStart hook",
            None => "",
        };
        return Diagnosis {
            cause: Cause::NoCheckIn {
                session: owned.evidence.clone(),
            },
            said: format!(
                "{} in the expected store, and no SessionStart check-in reached clank{hooks}",
                owned.shown
            ),
        };
    }
    let looked = candidates(attempt)
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let unproven = candidates(attempt)
        .into_iter()
        .map(|store| store.join("sessions").join(format!("{}.json", process.pid)))
        .filter(|record| {
            registration(record, attempt, process, since) == Some(Registration::Unproven)
        });
    let changed = attempt
        .resumes
        .is_none()
        .then(|| {
            candidates(attempt)
                .iter()
                .filter_map(|store| changed_since(attempt, store, since))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let unowned: Vec<String> = unproven
        .chain(changed)
        .map(|p| p.display().to_string())
        .collect();
    let seen = match unowned.is_empty() {
        true => format!("nothing of this start was found in {looked}"),
        false => format!(
            "nothing ties a session to this start, though {} changed since it began and \
             may be its",
            unowned.join(", ")
        ),
    };
    let alive = process.birth.as_ref().map(|b| b.still_holds(process.pid));
    match alive {
        Some(false) if unowned.is_empty() => Diagnosis {
            cause: Cause::Exited,
            said: format!(
                "its process (pid {}) exited without checking in, and {seen}",
                process.pid
            ),
        },
        Some(false) => Diagnosis {
            cause: Cause::Unknown,
            said: format!(
                "the cause is unknown: its process (pid {}) exited without checking in, and \
                 {seen}",
                process.pid
            ),
        },
        Some(true) => Diagnosis {
            cause: Cause::Unknown,
            said: format!(
                "the cause is unknown: its process (pid {}) still runs, and {seen} (it may be \
                 waiting at a prompt)",
                process.pid
            ),
        },
        None => Diagnosis {
            cause: Cause::Unknown,
            said: format!(
                "the cause is unknown: whether its process (pid {}) still runs cannot be told, \
                 and {seen}",
                process.pid
            ),
        },
    }
}

fn store_shown(store: Option<&Path>) -> String {
    store.map_or_else(|| "its store".into(), |s| s.display().to_string())
}

/// The stores this start's session could be in: the expected one first,
/// then each other the store variable selects by its readings.
fn candidates(attempt: &StartAttempt) -> Vec<PathBuf> {
    if attempt.tool != Tool::Claude {
        return attempt.store.iter().cloned().collect();
    }
    let mut out: Vec<PathBuf> = Vec::new();
    let default = attempt.home.as_ref().map(|home| home.join(".claude"));
    for store in [attempt.store.clone(), default, Some(attempt.cwd.clone())]
        .into_iter()
        .flatten()
    {
        if !out.iter().any(|seen| same_dir(seen, &store)) {
            out.push(store);
        }
    }
    out
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || dunce::canonicalize(a)
            .ok()
            .zip(dunce::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
}

/// Filesystems keep whole seconds on some volumes, so a file first written
/// in the second the start began still counts.
fn whole_second(at: SystemTime) -> SystemTime {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(d.as_secs()))
        .unwrap_or(at)
}

/// Evidence of this start, tied to it, and the store it is in.
struct Owned {
    store: PathBuf,
    evidence: PathBuf,
    /// The evidence, as a sentence's subject.
    shown: String,
}

/// The first candidate store holding evidence of this start: its process's
/// own record, then the session it resumes, written since it began.
fn owned(
    attempt: &StartAttempt,
    process: &crate::agent_store::StartProcess,
    since: SystemTime,
) -> Option<Owned> {
    if attempt.tool != Tool::Claude {
        return None;
    }
    let pid = process.pid;
    let stores = candidates(attempt);
    let registered = stores.iter().find_map(|store| {
        let record = store.join("sessions").join(format!("{pid}.json"));
        let Some(Registration::Ours(session)) = registration(&record, attempt, process, since)
        else {
            return None;
        };
        Some(Owned {
            store: store.clone(),
            shown: format!(
                "its process (pid {pid}) registered session {session} at {}",
                record.display()
            ),
            evidence: record,
        })
    });
    registered.or_else(|| {
        let id = attempt.resumes.as_ref()?;
        stores.iter().find_map(|store| {
            let transcript = project_dir(attempt, store).join(format!("{}.jsonl", id.as_str()));
            let modified = std::fs::metadata(&transcript).ok()?.modified().ok()?;
            (modified >= since).then(|| Owned {
                store: store.clone(),
                shown: format!("its session {}", transcript.display()),
                evidence: transcript,
            })
        })
    })
}

/// What a record of a running process under the start's pid is to it.
#[derive(Debug, PartialEq, Eq)]
enum Registration {
    /// The start's own process: its session.
    Ours(String),
    /// Of the start's directory and begun since it, but of a process
    /// generation that cannot be told apart from a later one reusing the
    /// pid.
    Unproven,
}

/// `record` as evidence of this start, `None` when it is another
/// directory's or older than the start. A pid outlives its process, so a
/// record is the start's own only when its process began when the start's
/// did: Claude's `procStart` is that process's start time, which exec does
/// not change, and the start's saved birth token is the same kernel
/// field.
fn registration(
    record: &Path,
    attempt: &StartAttempt,
    process: &crate::agent_store::StartProcess,
    since: SystemTime,
) -> Option<Registration> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Registered {
        session_id: String,
        cwd: PathBuf,
        started_at: u64,
        #[serde(default)]
        proc_start: Option<String>,
    }
    let registered: Registered = serde_json::from_slice(&std::fs::read(record).ok()?).ok()?;
    let started = SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(registered.started_at);
    if started < since || !same_dir(&registered.cwd, &attempt.cwd) {
        return None;
    }
    let born = match process.birth {
        Some(crate::proc_identity::ProcToken::MacStart { sec, .. }) => Some(sec),
        _ => None,
    };
    let recorded = registered.proc_start.as_deref().and_then(proc_start_second);
    Some(match born.zip(recorded) {
        Some((born, recorded)) if born == recorded => Registration::Ours(registered.session_id),
        _ => Registration::Unproven,
    })
}

/// Claude's `procStart`, `Wed Nov 25 04:24:24 2026`, as unix seconds. It is
/// UTC (2.1.308 on a machine in AEDT wrote the UTC wall time `ps -o
/// lstart` gave in local time), truncated to the second as the kernel's
/// start time is in the birth token, so the two are compared exactly.
fn proc_start_second(raw: &str) -> Option<u64> {
    let format = time::format_description::parse_borrowed::<1>(
        "[weekday repr:short] [month repr:short] [day padding:space] [hour]:[minute]:[second] \
         [year]",
    )
    .ok()?;
    let words: Vec<&str> = raw.split_whitespace().collect();
    let [weekday, month, day, clock, year] = words[..] else {
        return None;
    };
    let normal = format!("{weekday} {month} {day:>2} {clock} {year}");
    let at = time::PrimitiveDateTime::parse(&normal, &format).ok()?;
    u64::try_from(at.assume_utc().unix_timestamp()).ok()
}

fn project_dir(attempt: &StartAttempt, store: &Path) -> PathBuf {
    store
        .join("projects")
        .join(crate::cli::web::transcript::claude_project_dir(
            &attempt.cwd,
        ))
}

/// The newest session of this repo written in `store` since `since`,
/// whoever's it is.
fn changed_since(attempt: &StartAttempt, store: &Path, since: SystemTime) -> Option<PathBuf> {
    if attempt.tool != Tool::Claude {
        return None;
    }
    let mut found: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(project_dir(attempt, store))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|path| {
            let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
            (modified >= since).then_some((modified, path))
        })
        .collect();
    found.sort();
    found.pop().map(|(_, path)| path)
}

/// Whether `store`'s settings carry clank's SessionStart hook; `None`
/// when they cannot be read.
fn session_start_hooked(store: &Path) -> Option<bool> {
    let raw = match std::fs::read_to_string(store.join("settings.json")) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    };
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some(!crate::cli::setup::clank_hook_entries(&value, "SessionStart").is_empty())
}

/// A start as a status row shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Shown {
    pub(crate) failed: bool,
    pub(crate) line: String,
}

/// `attempt` at `now`, as status shows it.
pub(crate) fn shown(attempt: &StartAttempt, now: OffsetDateTime) -> Option<Shown> {
    Some(match judge(attempt, now)? {
        Outcome::Pending { due } => Shown {
            failed: false,
            line: format!(
                "starting, check-in due in {}",
                crate::age::duration((due - now).whole_seconds().max(0) as u64)
            ),
        },
        Outcome::Failed(d) => Shown {
            failed: true,
            line: format!("did not start: {}", d.said),
        },
    })
}

/// What an attending parent is told of `label`'s start at `now`, once: a
/// failed start, keyed by its id, so a diagnosis that later grows more
/// evidence is not told again.
pub(crate) fn stall(
    label: &clank_core::ids::AgentLabel,
    attempt: &StartAttempt,
    now: OffsetDateTime,
) -> Option<clank_core::turn_policy::Stall> {
    match judge(attempt, now)? {
        Outcome::Failed(d) => Some(clank_core::turn_policy::Stall {
            key: format!("{label}/start/{}", attempt.id),
            line: format!("`{label}` did not start: {}", d.said),
        }),
        Outcome::Pending { .. } => None,
    }
}

#[cfg(test)]
#[path = "start_check_tests.rs"]
pub(crate) mod tests;
