use super::*;
use std::time::Duration;

const SESSION: &str = "5b0f3d55-4a3e-4c55-9d1e-2f2f0f2d8a11";
const OTHER: &str = "7c1d2e3f-0a0b-4c0d-8e0f-101112131415";

/// A Claude start in a fresh repo of its own, asked for at `at`, with its
/// HOME and expected store (`HOME/.claude`) beside the repo, launched as a
/// process that is gone.
struct Fixture {
    _dir: tempfile::TempDir,
    attempt: StartAttempt,
}

impl Fixture {
    fn new(at: OffsetDateTime) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let repo = root.join("repo");
        let home = root.join("home");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let mut attempt = StartAttempt::new(Tool::Claude, &repo, at).unwrap();
        attempt.home = Some(home.clone());
        attempt.store = Some(home.join(".claude"));
        attempt.process = Some(gone_process_born(at));
        Fixture { _dir: dir, attempt }
    }

    fn repo(&self) -> &Path {
        &self.attempt.cwd
    }

    fn expected(&self) -> PathBuf {
        self.attempt.store.clone().unwrap()
    }

    /// A Claude session `id` of this repo, in `store`, last written at
    /// `modified`.
    fn session_in(&self, store: &Path, id: &str, modified: SystemTime) -> PathBuf {
        let dir = store
            .join("projects")
            .join(crate::cli::web::transcript::claude_project_dir(self.repo()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        std::fs::write(&path, "{}\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        path
    }

    /// Claude's record of the start's own process, in `store`, naming
    /// session `id` in `cwd`, begun at `started`.
    fn registered_in(&self, store: &Path, id: &str, cwd: &Path, started: SystemTime) -> PathBuf {
        register(store, self.pid(), id, cwd, started, Some(self.born()))
    }

    fn pid(&self) -> i32 {
        self.attempt.process.as_ref().unwrap().pid
    }

    fn born(&self) -> u64 {
        match self.attempt.process.as_ref().unwrap().birth {
            Some(crate::proc_identity::ProcToken::MacStart { sec, .. }) => sec,
            ref other => panic!("not a start time: {other:?}"),
        }
    }

    fn other_store(&self) -> PathBuf {
        self.attempt.home.as_ref().unwrap().join("custom")
    }

    fn failed(&self, now: OffsetDateTime) -> Diagnosis {
        match judge(&self.attempt, now) {
            Some(Outcome::Failed(d)) => d,
            other => panic!("expected a failure, got {other:?}"),
        }
    }
}

/// The start's process, gone, born in the second it was asked for: a pid
/// no process holds, with a birth token from a macOS start time.
fn gone_process_born(at: OffsetDateTime) -> crate::agent_store::StartProcess {
    crate::agent_store::StartProcess {
        pid: i32::MAX,
        birth: Some(crate::proc_identity::ProcToken::MacStart {
            sec: at.unix_timestamp() as u64,
            usec: 0,
        }),
    }
}

/// Claude's record of process `pid` in `store`: `<store>/sessions/<pid>.json`,
/// shaped as Claude Code 2.1.308 writes it, its process begun at unix
/// second `proc_start` when it names one.
fn register(
    store: &Path,
    pid: i32,
    id: &str,
    cwd: &Path,
    started: SystemTime,
    proc_start: Option<u64>,
) -> PathBuf {
    let dir = store.join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{pid}.json"));
    let ms = started
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let mut record = serde_json::json!({
        "pid": pid, "sessionId": id, "cwd": cwd, "startedAt": ms,
        "version": "2.1.308", "kind": "interactive", "entrypoint": "cli",
    });
    if let Some(sec) = proc_start {
        let format = time::format_description::parse_borrowed::<1>(
            "[weekday repr:short] [month repr:short] [day padding:space] \
             [hour]:[minute]:[second] [year]",
        )
        .unwrap();
        record["procStart"] = OffsetDateTime::from_unix_timestamp(sec as i64)
            .unwrap()
            .format(&format)
            .unwrap()
            .into();
    }
    std::fs::write(&path, record.to_string()).unwrap();
    path
}

fn started() -> OffsetDateTime {
    OffsetDateTime::now_utc() - time::Duration::minutes(5)
}

fn after_window() -> OffsetDateTime {
    started() + crate::agent_store::CHECK_IN_WITHIN + time::Duration::seconds(1)
}

/// A start is pending until its window ends, and judged only then: the
/// instant it falls due is when a waiting reader looks again.
#[test]
fn a_start_is_pending_inside_its_window_and_judged_at_its_end() {
    let at = started();
    let f = Fixture::new(at);
    let due = at + crate::agent_store::CHECK_IN_WITHIN;
    assert_eq!(
        judge(&f.attempt, due - time::Duration::seconds(1)),
        Some(Outcome::Pending { due })
    );
    assert_eq!(
        due_ahead(&f.attempt, due - time::Duration::seconds(1)),
        Some(SystemTime::from(due))
    );
    assert!(matches!(judge(&f.attempt, due), Some(Outcome::Failed(_))));
    assert_eq!(
        due_ahead(&f.attempt, due),
        None,
        "a failed start re-arms nothing"
    );
}

/// A launch whose exec failed is judged failed at once, inside its window,
/// with the error it returned, and leaves no deadline to wait for.
#[test]
fn a_failed_launch_is_judged_at_once_with_its_error() {
    let at = OffsetDateTime::now_utc();
    let mut f = Fixture::new(at);
    f.attempt.failed = Some("failed to exec `claude`: No such file or directory".into());
    let Some(Outcome::Failed(d)) = judge(&f.attempt, at) else {
        panic!("a failed launch is not pending")
    };
    assert_eq!(
        d.cause,
        Cause::LaunchFailed("failed to exec `claude`: No such file or directory".into())
    );
    assert!(d.said.contains("No such file or directory"), "{}", d.said);
    assert_eq!(due_ahead(&f.attempt, at), None);
}

/// The observed failure: Claude, handed an empty CLAUDE_CONFIG_DIR, kept
/// its whole config in the working directory, its record of the start's
/// own process included. That record ties the session to this start and
/// names the store it landed in.
#[test]
fn the_start_processs_own_record_in_the_working_directory_names_the_store_mismatch() {
    let f = Fixture::new(started());
    let record = f.registered_in(f.repo(), SESSION, f.repo(), SystemTime::now());
    f.session_in(f.repo(), SESSION, SystemTime::now());
    let d = f.failed(after_window());
    assert_eq!(
        d.cause,
        Cause::WrongStore {
            found: f.repo().to_path_buf()
        }
    );
    assert!(d.said.contains(&record.display().to_string()), "{}", d.said);
    assert!(d.said.contains(SESSION), "{}", d.said);
    assert!(
        d.said.contains(&f.expected().display().to_string()),
        "{}",
        d.said
    );
}

/// A record under the start's pid that is another process's (another
/// directory, or begun before this start: a reused pid) is not this
/// start's.
#[test]
fn a_record_of_another_process_under_the_same_pid_is_not_this_starts() {
    let f = Fixture::new(started());
    let elsewhere = f.repo().parent().unwrap().to_path_buf();
    f.registered_in(f.repo(), SESSION, &elsewhere, SystemTime::now());
    assert_eq!(f.failed(after_window()).cause, Cause::Exited);
    f.registered_in(
        f.repo(),
        SESSION,
        f.repo(),
        SystemTime::now() - Duration::from_secs(3600),
    );
    assert_eq!(f.failed(after_window()).cause, Cause::Exited);
}

/// The converse of a reused pid: the start's process is gone and a later
/// Claude took its pid, in the same repo, after the start began. Its
/// record is of another process generation (its process began later than
/// the start's), so it is not the start's own: it is named as a candidate
/// and the cause stays unknown. A record that does not say when its
/// process began cannot be told apart, and is a candidate too.
#[test]
fn a_later_process_reusing_the_pid_is_only_a_candidate() {
    let f = Fixture::new(started());
    let record = register(
        f.repo(),
        f.pid(),
        OTHER,
        f.repo(),
        SystemTime::now(),
        Some(f.born() + 120),
    );
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::Unknown, "{}", d.said);
    assert!(d.said.contains(&record.display().to_string()), "{}", d.said);
    assert!(d.said.contains("may be its"), "{}", d.said);
    assert!(
        !d.said.contains(OTHER),
        "never claimed as its session: {}",
        d.said
    );

    register(f.repo(), f.pid(), OTHER, f.repo(), SystemTime::now(), None);
    assert_eq!(f.failed(after_window()).cause, Cause::Unknown);

    f.registered_in(f.repo(), SESSION, f.repo(), SystemTime::now());
    assert!(matches!(
        f.failed(after_window()).cause,
        Cause::WrongStore { .. }
    ));
}

/// Claude's `procStart` reads as the UTC second its process began, as
/// recorded by 2.1.308 and 2.1.332 on this machine.
#[test]
fn claudes_process_start_reads_as_its_unix_second() {
    assert_eq!(
        proc_start_second("Wed Nov 25 04:24:24 2026"),
        Some(1_795_580_664)
    );
    assert_eq!(
        proc_start_second("Sat Dec  5 01:35:04 2026"),
        Some(1_796_434_504)
    );
    assert_eq!(proc_start_second("not a time"), None);
}

/// A session of the same repo changing in another store while a fresh
/// start failed may be anyone's: another Claude working there. It is named
/// as a candidate, the cause stays unknown, and no store mismatch or
/// silent hook is claimed. A session that changed before the start began
/// is not even a candidate.
#[test]
fn a_concurrent_session_beside_a_fresh_failed_start_is_only_a_candidate() {
    let mut f = Fixture::new(started());
    let default = f.expected();
    f.attempt.store = Some(f.other_store());
    f.session_in(
        &default,
        OTHER,
        SystemTime::now() - Duration::from_secs(3600),
    );
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::Exited, "{}", d.said);

    let active = f.session_in(&default, OTHER, SystemTime::now());
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::Unknown, "{}", d.said);
    assert!(d.said.contains(&active.display().to_string()), "{}", d.said);
    assert!(d.said.contains("may be its"), "{}", d.said);
    assert!(!d.said.contains("chose another"), "{}", d.said);
}

/// The start's own evidence outranks another session's activity: with its
/// process's record in the expected store, a session changing in another
/// store names nothing.
#[test]
fn the_starts_own_record_outranks_another_sessions_activity() {
    let f = Fixture::new(started());
    let record = f.registered_in(&f.expected(), SESSION, f.repo(), SystemTime::now());
    f.session_in(f.repo(), OTHER, SystemTime::now());
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::NoCheckIn { session: record });
}

/// The start's own session in the expected store, with no check-in, names
/// the missing check-in, and says whether that store has clank's hook.
#[test]
fn the_starts_session_in_the_expected_store_without_a_check_in_names_the_hook() {
    let f = Fixture::new(started());
    let record = f.registered_in(&f.expected(), SESSION, f.repo(), SystemTime::now());
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::NoCheckIn { session: record });
    assert!(d.said.contains("no clank SessionStart hook"), "{}", d.said);

    crate::cli::setup::install_provider(
        f.attempt.home.as_ref().unwrap(),
        Tool::Claude,
        &f.expected(),
        false,
        false,
        false,
        &mut Vec::new(),
    )
    .unwrap();
    let d = f.failed(after_window());
    assert!(
        d.said.contains("has clank's SessionStart hook"),
        "{}",
        d.said
    );
}

/// A resume knows its session: found by its id in whichever store holds
/// it, another store's included, and only by it. Other sessions changing
/// in the alternate store are neither its evidence nor candidates.
#[test]
fn a_resume_is_known_by_its_session_in_every_store() {
    let mut f = Fixture::new(started());
    f.attempt.resumes = Some(clank_core::SessionId::parse(SESSION).unwrap());
    f.session_in(f.repo(), OTHER, SystemTime::now());
    f.session_in(&f.expected(), OTHER, SystemTime::now());
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::Exited, "{}", d.said);

    let elsewhere = f.session_in(f.repo(), SESSION, SystemTime::now());
    let d = f.failed(after_window());
    assert_eq!(
        d.cause,
        Cause::WrongStore {
            found: f.repo().to_path_buf()
        }
    );
    assert!(
        d.said.contains(&elsewhere.display().to_string()),
        "{}",
        d.said
    );

    std::fs::remove_file(&elsewhere).unwrap();
    let own = f.session_in(&f.expected(), SESSION, SystemTime::now());
    assert_eq!(
        f.failed(after_window()).cause,
        Cause::NoCheckIn { session: own }
    );
}

/// With nothing of the start found, a process gone is the cause; one still
/// running, or one that cannot be told, leaves the cause unknown, and the
/// judgment says so rather than guessing.
#[test]
fn without_evidence_the_process_decides_and_otherwise_the_cause_is_unknown() {
    let mut f = Fixture::new(started());
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::Exited);
    assert!(d.said.contains("exited"), "{}", d.said);

    let me = std::process::id() as i32;
    f.attempt.process = Some(crate::agent_store::StartProcess {
        pid: me,
        birth: crate::proc_identity::token_for(me),
    });
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::Unknown);
    assert!(d.said.starts_with("the cause is unknown"), "{}", d.said);

    f.attempt.process = Some(crate::agent_store::StartProcess {
        pid: me,
        birth: None,
    });
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::Unknown);
    assert!(d.said.contains("cannot be told"), "{}", d.said);
}

/// A start asked for that no `clank agent start` ever took up names the
/// pane that never launched it.
#[test]
fn a_start_never_launched_names_its_pane() {
    let mut f = Fixture::new(started());
    f.attempt.process = None;
    let d = f.failed(after_window());
    assert_eq!(d.cause, Cause::NeverLaunched);
    assert!(d.said.contains("no `clank agent start` ran"), "{}", d.said);
}

/// An attending parent is told a failed start once, by its id: a later
/// look with more evidence tells nothing new, and a pending start tells
/// nothing at all.
#[test]
fn a_failed_start_stalls_once_by_its_id() {
    let f = Fixture::new(started());
    let label = clank_core::ids::AgentLabel::parse("claude").unwrap();
    assert_eq!(stall(&label, &f.attempt, started()), None);
    let first = stall(&label, &f.attempt, after_window()).unwrap();
    f.registered_in(f.repo(), SESSION, f.repo(), SystemTime::now());
    let later = stall(&label, &f.attempt, after_window()).unwrap();
    assert_eq!(first.key, later.key);
    assert_ne!(first.line, later.line);
    assert_eq!(first.key, format!("claude/start/{}", f.attempt.id));
}

/// `label`'s start in `repo`, asked for so its window ends `due_in` from
/// now, by a process that is gone, whose session landed in `repo` itself,
/// as Claude Code 2.1.353 kept it under an empty CLAUDE_CONFIG_DIR, with
/// its record of the start's process: that start, and that record.
pub(crate) fn landed_in_the_repo(
    repo: &Path,
    label: &clank_core::ids::AgentLabel,
    due_in: time::Duration,
) -> (StartAttempt, PathBuf) {
    let repo = dunce::canonicalize(repo).unwrap();
    let home = repo.join(".clank/test-home");
    let at = OffsetDateTime::now_utc() + due_in - crate::agent_store::CHECK_IN_WITHIN;
    let mut attempt = StartAttempt::new(Tool::Claude, &repo, at).unwrap();
    attempt.home = Some(home.clone());
    attempt.store = Some(home.join(".claude"));
    attempt.process = Some(gone_process_born(at));
    let dir = repo
        .join("projects")
        .join(crate::cli::web::transcript::claude_project_dir(&repo));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{SESSION}.jsonl")), "{}\n").unwrap();
    let record = register(
        &repo,
        i32::MAX,
        SESSION,
        &repo,
        SystemTime::now(),
        Some(at.unix_timestamp() as u64),
    );
    crate::agent_store::arm_start(&repo, label, &attempt).unwrap();
    (attempt, record)
}
