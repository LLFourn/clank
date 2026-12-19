//! Is a tool's session still resumable?
//!
//! One probe, shared by every caller that is about to hand a session
//! id to a tool. `clank open` and `clank fork` asked the same question
//! and answered it differently — open checked, fork did not — which is
//! how a dangling binding reached `--resume` and launched nothing
//! (fork-stale-binding-launches-fresh).

use std::path::{Path, PathBuf};

use clank_core::agent_config::LaunchConfig;
use clank_core::vocab::Tool;

/// The HOME whose session stores a pane launched under `launch` in `repo`
/// reads: the profile's `HOME` (a relative one is the pane's, under
/// `repo`; an empty one names none), else `caller`'s. A session is looked for where the launch that
/// resumes or forks it will look.
pub(crate) fn store_home(
    launch: Option<&LaunchConfig>,
    repo: &Path,
    caller: Option<&Path>,
) -> Option<PathBuf> {
    match crate::cli::setup::profile_home(launch) {
        Some(home) => Some(repo.join(home)),
        None => caller.map(Path::to_path_buf),
    }
}

/// Where `tool`, launched in `repo` under `launch`, keeps the sessions
/// [`session_jsonl_exists`] looks for: Claude's and Codex's store as their
/// start pins it ([`crate::cli::setup::LaunchStore`]), every other tool's HOME
/// ([`store_home`]). `None` when it cannot be told.
pub(crate) fn store_root(
    tool: &Tool,
    launch: Option<&LaunchConfig>,
    repo: &Path,
    caller: &dyn crate::agent_env::Ambient,
) -> Option<PathBuf> {
    match tool {
        Tool::Claude | Tool::Codex => {
            crate::cli::setup::LaunchStore::of(repo, *tool, launch, caller)
                .ok()
                .map(|store| store.store().to_path_buf())
        }
        _ => store_home(launch, repo, caller.home().as_deref()),
    }
}

/// Whether `session_id` is in the store [`store_root`] names. `None` = the
/// tool's store can't be probed yet — never conflated with "session gone"
/// (codex e5d0880).
pub(crate) fn session_jsonl_exists(
    tool: &Tool,
    session_id: &str,
    store: Option<&Path>,
) -> Option<bool> {
    // opencode's store can't be probed until opencode-agent-tool M2:
    // UNKNOWN unconditionally — with or without a HOME, a valid
    // binding must never read as "definitely gone" (codex 5764fcf).
    if matches!(tool, Tool::OpenCode) {
        return None;
    }
    // No store keeps the pre-existing "not resumable" answer for the
    // probeable tools.
    let Some(store) = store else {
        return Some(false);
    };
    match tool {
        Tool::Claude => Some(claude_session_jsonl_exists(store, session_id)),
        Tool::Codex => Some(codex_session_jsonl_exists(store, session_id)),
        Tool::Grok => Some(grok_session_dir_exists(store, session_id)),
        Tool::OpenCode => None, // unreachable; kept exhaustive
        Tool::Agy => Some(agy_conversation_exists(store, session_id)),
    }
}

/// agy 1.5.25 keeps each conversation it creates as
/// `~/.gemini/antigravity-cli/conversations/<id>.db`, and resumed one of
/// those by `--conversation <id>`.
fn agy_conversation_exists(home: &Path, session_id: &str) -> bool {
    home.join(".gemini/antigravity-cli/conversations")
        .join(format!("{session_id}.db"))
        .is_file()
}

/// Grok stores sessions as `~/.grok/sessions/<encoded-cwd>/<id>/`
/// directories (no per-session jsonl at a fixed depth); the session
/// is resumable iff its dir exists under any cwd group.
fn grok_session_dir_exists(home: &Path, session_id: &str) -> bool {
    let root = home.join(".grok").join("sessions");
    let Ok(groups) = std::fs::read_dir(&root) else {
        return false;
    };
    groups.flatten().any(|g| g.path().join(session_id).is_dir())
}

fn claude_session_jsonl_exists(store: &Path, session_id: &str) -> bool {
    let projects = store.join("projects");
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return false;
    };
    let file_name = format!("{session_id}.jsonl");
    for entry in entries.flatten() {
        if entry.path().join(&file_name).is_file() {
            return true;
        }
    }
    false
}

fn codex_session_jsonl_exists(store: &Path, session_id: &str) -> bool {
    !codex_rollouts(&store.join("sessions"), session_id).is_empty()
}

/// Every rollout of `session_id` under codex's `sessions` dir, by the
/// path it is read from, with when it was last written. Codex 0.177
/// compresses an idle `rollout-<stamp>-<id>.jsonl` in place to
/// `.jsonl.zst` and writes the `.jsonl` back when the session is resumed
/// or forked (docs/harness-support.toml, `resume_compressed_rollout`),
/// so a compressed rollout is the session's, named by its `.jsonl` path.
pub(crate) fn codex_rollouts(
    sessions: &Path,
    session_id: &str,
) -> Vec<(PathBuf, std::time::SystemTime)> {
    let mut found = Vec::new();
    walk_rollouts(sessions, session_id, &mut found);
    found
}

fn walk_rollouts(dir: &Path, session_id: &str, out: &mut Vec<(PathBuf, std::time::SystemTime)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_rollouts(&path, session_id, out);
            continue;
        }
        let Some(plain) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| codex_rollout_name(n, session_id))
        else {
            continue;
        };
        if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
            out.push((path.with_file_name(plain), modified));
        }
    }
}

const COMPRESSED: &str = ".zst";

/// `name` as the plain `.jsonl` name of a rollout of `session_id`.
fn codex_rollout_name<'a>(name: &'a str, session_id: &str) -> Option<&'a str> {
    let plain = name.strip_suffix(COMPRESSED).unwrap_or(name);
    let stem = plain.strip_suffix(".jsonl")?;
    let stamp = stem.strip_prefix("rollout-")?;
    stamp
        .strip_suffix(session_id)
        .is_some_and(|s| s.is_empty() || s.ends_with('-'))
        .then_some(plain)
}

/// The compressed file `rollout` (a `.jsonl` path) is kept in while
/// codex holds it only compressed.
pub(crate) fn codex_compressed(rollout: &Path) -> Option<PathBuf> {
    if rollout.exists() {
        return None;
    }
    let mut name = rollout.file_name()?.to_os_string();
    name.push(COMPRESSED);
    Some(rollout.with_file_name(name)).filter(|z| z.is_file())
}

/// What the bound session's own record last said of the model it ran on.
/// An observation of the past, never the live model: an interactive switch
/// since the last recorded turn is not in it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub(crate) enum RecordedModel {
    /// The latest turn of this session that names one.
    Recorded {
        model: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// When the record dates that turn.
        #[serde(skip_serializing_if = "Option::is_none")]
        at: Option<String>,
        /// The turn is older than the binding's latest bind, so a start
        /// since (which may have pinned another model) has not taken a
        /// turn yet.
        before_bind: bool,
    },
    Unknown {
        why: String,
    },
}

/// How far back from its end a record is searched for a model.
const RECORD_SEARCH: u64 = 8 << 20;

/// [`RecordedModel`] of `session`, launched in `repo` under `launch`: its
/// record is looked for in the store that launch selects, as
/// [`crate::cli::setup::provider_paths_in`] resolves it in `repo`, and only a
/// line of this session counts.
pub(crate) fn recorded_model(
    session: &clank_core::agent_config::Session,
    launch: Option<&LaunchConfig>,
    repo: &Path,
    caller: &dyn crate::agent_env::Ambient,
) -> RecordedModel {
    let unknown = |why: String| RecordedModel::Unknown { why };
    let adapter = clank_core::harness::of(session.tool);
    let Some(record) = &adapter.models.record else {
        return unknown(format!("{} keeps no record clank reads", adapter.name));
    };
    let path = match model_record_path(session, launch, repo, caller) {
        Ok(path) => path,
        Err(why) => return unknown(why),
    };
    let id = session.id.as_str();
    let found = last_line(&path, RECORD_SEARCH, |line| {
        (record.read)(line).filter(|e| e.session.as_deref().is_none_or(|s| s == id))
    });
    match found {
        Ok(Some(e)) => RecordedModel::Recorded {
            before_bind: earlier(e.at.as_deref(), &session.updated_at),
            model: e.model,
            effort: e.effort,
            at: e.at,
        },
        Ok(None) => unknown(format!(
            "no turn of session {id} names a model in {}",
            path.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            unknown(format!("no record of session {id} at {}", path.display()))
        }
        Err(e) => unknown(format!("reading {}: {e}", path.display())),
    }
}

fn model_record_path(
    session: &clank_core::agent_config::Session,
    launch: Option<&LaunchConfig>,
    repo: &Path,
    caller: &dyn crate::agent_env::Ambient,
) -> Result<PathBuf, String> {
    let (home, store) = crate::cli::setup::provider_paths_in(repo, session.tool, launch, caller)
        .map_err(|e| format!("{e:#}"))?;
    let path = crate::cli::web::transcript::transcript_in(
        session.tool,
        session.id.as_str(),
        session.transcript.as_deref().map(Path::new),
        repo,
        &store,
        &home,
    )
    .ok_or_else(|| {
        format!(
            "no record of session {} under {}",
            session.id,
            store.display()
        )
    })?;
    if session.tool == Tool::Codex
        && let Some(compressed) = codex_compressed(&path)
    {
        return Err(format!(
            "codex has compressed session {}'s rollout to {}, which clank does not read; \
             resuming the session restores it",
            session.id,
            compressed.display()
        ));
    }
    Ok(match session.tool {
        Tool::Grok => path.with_file_name("events.jsonl"),
        _ => path,
    })
}

/// `at` is an instant before `bound`. Unknown either way is not earlier.
fn earlier(at: Option<&str>, bound: &str) -> bool {
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};
    let parse = |s: &str| OffsetDateTime::parse(s, &Rfc3339).ok();
    at.and_then(parse)
        .zip(parse(bound))
        .is_some_and(|(at, bound)| at < bound)
}

/// The value `read` finds in the last line of `path` it finds one in,
/// searching at most `limit` bytes back from the end. A line is only read
/// whole: one still being written, or cut by the limit, is not.
fn last_line<T>(
    path: &Path,
    limit: u64,
    mut read: impl FnMut(&str) -> Option<T>,
) -> std::io::Result<Option<T>> {
    use std::io::{Read, Seek, SeekFrom};
    const CHUNK: u64 = 64 << 10;
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let floor = len.saturating_sub(limit);
    let mut end = len;
    let mut after = Vec::new();
    while end > floor {
        let start = end.saturating_sub(CHUNK).max(floor);
        let mut buf = vec![0; (end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut buf)?;
        buf.extend_from_slice(&after);
        let cut = match (start, buf.iter().position(|b| *b == b'\n')) {
            (0, _) => 0,
            (_, Some(i)) => i + 1,
            (_, None) => buf.len(),
        };
        for line in buf[cut..].split(|b| *b == b'\n').rev() {
            if !line.windows(5).any(|w| w == b"model") {
                continue;
            }
            if let Some(found) = std::str::from_utf8(line).ok().and_then(&mut read) {
                return Ok(Some(found));
            }
        }
        after = buf[..cut].to_vec();
        end = start;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agy_conversation_is_resumable_while_its_store_holds_it() {
        let home = tempfile::tempdir().unwrap();
        let id = "432e3230-0fe6-4203-8cbf-f9863b53e417";
        assert_eq!(
            session_jsonl_exists(&Tool::Agy, id, Some(home.path())),
            Some(false)
        );
        let store = home.path().join(".gemini/antigravity-cli/conversations");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join(format!("{id}.db")), b"").unwrap();
        assert_eq!(
            session_jsonl_exists(&Tool::Agy, id, Some(home.path())),
            Some(true)
        );
    }

    /// A codex session is in its store whether its rollout is plain or
    /// compressed, and is found by its own id only: a rollout of another
    /// id, or another file beside it, is not it.
    #[test]
    fn a_codex_rollout_is_present_plain_or_compressed() {
        let sid = "019fd9e3-9263-74c1-866e-177b1ddf4a66";
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join(".codex/sessions/2026/08/07");
        std::fs::create_dir_all(&day).unwrap();
        let store = home.path().join(".codex");
        let probe = || session_jsonl_exists(&Tool::Codex, sid, Some(&store));
        for other in [
            format!("rollout-2026-08-07T11-43-17-{sid}.jsonl.gz"),
            format!("rollout-2026-08-07T11-43-17-{sid}.jsonl.zst.tmp"),
            format!("rollout-2026-08-07T11-43-17-{sid}x.jsonl.zst"),
            format!("rollout-2026-08-07T11-43-17-x{sid}.jsonl.zst"),
            format!("notes-{sid}.jsonl.zst"),
        ] {
            std::fs::write(day.join(other), b"").unwrap();
        }
        assert_eq!(probe(), Some(false));
        let plain = day.join(format!("rollout-2026-08-07T11-43-17-{sid}.jsonl"));
        let compressed = day.join(format!("rollout-2026-08-07T11-43-17-{sid}.jsonl.zst"));
        std::fs::write(&compressed, b"").unwrap();
        assert_eq!(probe(), Some(true));
        let sessions = home.path().join(".codex/sessions");
        assert_eq!(
            codex_rollouts(&sessions, sid)
                .into_iter()
                .map(|(p, _)| p)
                .collect::<Vec<_>>(),
            std::slice::from_ref(&plain),
            "named by the path codex restores it to"
        );
        assert_eq!(codex_compressed(&plain), Some(compressed.clone()));
        std::fs::copy(&compressed, &plain).unwrap();
        assert_eq!(
            codex_compressed(&plain),
            None,
            "the plain rollout is read while it exists"
        );
        std::fs::remove_file(&compressed).unwrap();
        assert_eq!(probe(), Some(true));
    }

    mod recorded {
        use super::super::*;
        use clank_core::agent_config::Session;

        const SID: &str = "01a279b9-6e52-7733-9ec9-32ca2420deb2";

        fn session(tool: Tool, id: &str, bound_at: &str) -> Session {
            Session {
                id: clank_core::ids::SessionId::parse(id).unwrap(),
                tool,
                updated_at: bound_at.into(),
                transcript: None,
            }
        }

        fn write(path: &Path, lines: &[String]) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, lines.join("\n") + "\n").unwrap();
        }

        fn turn_context(at: &str, model: &str) -> String {
            serde_json::json!({"timestamp": at, "type": "turn_context",
                "payload": {"model": model, "effort": "xhigh"}})
            .to_string()
        }

        fn env(home: &Path, pairs: &[(&str, &str)]) -> crate::agent_env::Stated {
            crate::agent_env::Stated::saying(pairs).at(home, home)
        }

        /// The interactive switch the report missed: the later turn's
        /// model is the one said, the pin is no part of it, and the
        /// rollout is found under the launch's own CODEX_HOME rather than
        /// the caller's HOME.
        #[test]
        fn a_codex_rollout_says_its_latest_turns_model_in_the_profiles_home() {
            let home = tempfile::tempdir().unwrap();
            let profile = home.path().join("codex-profile");
            write(
                &profile.join(format!(
                    "sessions/2026/12/15/rollout-2026-12-15T23-42-05-{SID}.jsonl"
                )),
                &[
                    turn_context("2026-12-15T12:42:06.505Z", "gpt-6-astra"),
                    r#"{"type":"response_item","payload":{"text":"long"}}"#.into(),
                    turn_context("2026-12-15T13:01:48.874Z", "gpt-6.3-astra"),
                    r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#.into(),
                ],
            );
            let launch = LaunchConfig {
                env: [("CODEX_HOME".into(), profile.to_string_lossy().into_owned())].into(),
                model: Some("pinned-but-not-evidence".into()),
                ..Default::default()
            };
            let got = recorded_model(
                &session(Tool::Codex, SID, "2026-12-15T12:42:00Z"),
                Some(&launch),
                home.path(),
                &env(home.path(), &[]),
            );
            assert_eq!(
                got,
                RecordedModel::Recorded {
                    model: "gpt-6.3-astra".into(),
                    effort: Some("xhigh".into()),
                    at: Some("2026-12-15T13:01:48.874Z".into()),
                    before_bind: false,
                }
            );
            let elsewhere = recorded_model(
                &session(Tool::Codex, SID, "2026-12-15T12:42:00Z"),
                None,
                home.path(),
                &env(home.path(), &[]),
            );
            assert!(
                matches!(elsewhere, RecordedModel::Unknown { .. }),
                "without the profile the rollout is not in HOME/.codex: {elsewhere:?}"
            );
        }

        /// A codex launch's CODEX_HOME is where its session is both looked
        /// for and read: the profile's, absolute or under the repo, else
        /// the caller's, with an empty one unset; else HOME/.codex.
        #[test]
        fn codex_presence_and_record_look_in_the_launchs_codex_home() {
            let scratch = tempfile::tempdir().unwrap();
            let home = scratch.path().join("home");
            let repo = scratch.path().join("repo");
            let absolute = scratch.path().join("profile");
            let launch = |value: &str| LaunchConfig {
                env: [("CODEX_HOME".into(), value.into())].into(),
                ..Default::default()
            };
            let cases = [
                (
                    Some(launch(&absolute.to_string_lossy())),
                    vec![],
                    absolute.clone(),
                ),
                (Some(launch("rel")), vec![], repo.join("rel")),
                (
                    None,
                    vec![("CODEX_HOME", "/inherited")],
                    PathBuf::from("/inherited"),
                ),
                (
                    Some(launch("")),
                    vec![("CODEX_HOME", "/inherited")],
                    home.join(".codex"),
                ),
                (None, vec![], home.join(".codex")),
            ];
            for (launch, caller, store) in &cases {
                assert_eq!(
                    store_root(&Tool::Codex, launch.as_ref(), &repo, &env(&home, caller)).as_ref(),
                    Some(store),
                    "{launch:?} {caller:?}"
                );
            }
            for (launch, _, store) in &cases[..2] {
                let caller = env(&home, &[]);
                let rollout = format!("sessions/2026/12/15/rollout-x-{SID}.jsonl");
                let lines = [turn_context("2026-12-15T12:42:06Z", "gpt-6-astra")];
                let present = || {
                    let store = store_root(&Tool::Codex, launch.as_ref(), &repo, &caller);
                    session_jsonl_exists(&Tool::Codex, SID, store.as_deref())
                };
                let model = || {
                    recorded_model(
                        &session(Tool::Codex, SID, "2026-12-15T00:00:00Z"),
                        launch.as_ref(),
                        &repo,
                        &caller,
                    )
                };
                write(&home.join(".codex").join(&rollout), &lines);
                assert_eq!(present(), Some(false), "{store:?}");
                assert!(
                    matches!(model(), RecordedModel::Unknown { .. }),
                    "{store:?}"
                );
                write(&store.join(&rollout), &lines);
                assert_eq!(present(), Some(true), "{store:?}");
                assert!(
                    matches!(model(), RecordedModel::Recorded { .. }),
                    "{store:?}: {:?}",
                    model()
                );
                std::fs::remove_dir_all(store).unwrap();
                std::fs::remove_dir_all(home.join(".codex")).unwrap();
            }
        }

        /// A compressed rollout's model is unknown for that reason, never
        /// read as JSONL and never said to be absent: found by its id, or
        /// at the `.jsonl` path the binding recorded before codex
        /// compressed it. The compressed bytes here would read as a turn.
        #[test]
        fn a_compressed_rollouts_model_is_unknown_because_compressed() {
            let home = tempfile::tempdir().unwrap();
            let plain = home
                .path()
                .join(format!(".codex/sessions/2026/07/02/rollout-x-{SID}.jsonl"));
            let compressed = plain.with_file_name(format!("rollout-x-{SID}.jsonl.zst"));
            write(
                &compressed,
                &[turn_context("2026-07-02T00:00:00Z", "gpt-6-astra")],
            );
            let mut bound = session(Tool::Codex, SID, "2026-12-16T00:00:00Z");
            for recorded in [None, Some(plain.to_string_lossy().into_owned())] {
                bound.transcript = recorded;
                let got = recorded_model(&bound, None, home.path(), &env(home.path(), &[]));
                let RecordedModel::Unknown { why } = &got else {
                    panic!("{got:?}")
                };
                assert!(
                    why.contains("compressed") && why.contains(&*compressed.to_string_lossy()),
                    "{why}"
                );
            }
            std::fs::remove_file(&compressed).unwrap();
            let got = recorded_model(&bound, None, home.path(), &env(home.path(), &[]));
            let RecordedModel::Unknown { why } = &got else {
                panic!("{got:?}")
            };
            assert!(why.starts_with("no record"), "absent is absent: {why}");
        }

        /// A start since the last recorded turn (one that may pass another
        /// pin) has not been confirmed by the record.
        #[test]
        fn a_turn_older_than_the_binding_is_marked_so() {
            let home = tempfile::tempdir().unwrap();
            write(
                &home
                    .path()
                    .join(format!(".codex/sessions/2026/12/15/rollout-x-{SID}.jsonl")),
                &[turn_context("2026-12-15T12:42:06Z", "gpt-6-astra")],
            );
            let got = recorded_model(
                &session(Tool::Codex, SID, "2026-12-16T09:00:00.123456Z"),
                None,
                home.path(),
                &env(home.path(), &[]),
            );
            assert!(
                matches!(
                    got,
                    RecordedModel::Recorded {
                        before_bind: true,
                        ..
                    }
                ),
                "{got:?}"
            );
        }

        /// Rebinding to a session that has taken no turn says nothing of
        /// the session bound before it.
        #[test]
        fn a_rebound_session_never_inherits_the_previous_ones_model() {
            let home = tempfile::tempdir().unwrap();
            write(
                &home
                    .path()
                    .join(format!(".codex/sessions/2026/12/15/rollout-x-{SID}.jsonl")),
                &[turn_context("2026-12-15T12:42:06Z", "gpt-6-astra")],
            );
            let fresh = "01a27a86-4192-7990-b5d0-515730ea259d";
            let got = recorded_model(
                &session(Tool::Codex, fresh, "2026-12-16T00:00:00Z"),
                None,
                home.path(),
                &env(home.path(), &[]),
            );
            let RecordedModel::Unknown { why } = got else {
                panic!("{got:?}")
            };
            assert!(why.contains(fresh), "{why}");
        }

        /// A Claude transcript carries lines of another session (a fork's
        /// copied history): only this session's own turns count, and
        /// Claude's store is the profile's CLAUDE_CONFIG_DIR.
        #[test]
        fn a_claude_transcripts_lines_of_another_session_are_not_its_evidence() {
            let home = tempfile::tempdir().unwrap();
            let store = home.path().join("claude-profile");
            let repo = home.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let line = |session: &str, model: &str| {
                serde_json::json!({"type": "assistant", "sessionId": session,
                    "timestamp": "2026-12-16T01:00:00Z", "message": {"model": model}})
                .to_string()
            };
            let path = store
                .join("projects")
                .join(crate::cli::web::transcript::claude_project_dir(&repo))
                .join(format!("{SID}.jsonl"));
            write(
                &path,
                &[
                    line(SID, "claude-opus-5-5"),
                    line("the-source", "claude-sonnet-5"),
                ],
            );
            let launch = LaunchConfig {
                env: [(
                    "CLAUDE_CONFIG_DIR".into(),
                    store.to_string_lossy().into_owned(),
                )]
                .into(),
                ..Default::default()
            };
            let got = recorded_model(
                &session(Tool::Claude, SID, "2026-12-16T00:00:00Z"),
                Some(&launch),
                &repo,
                &env(home.path(), &[]),
            );
            assert!(
                matches!(&got, RecordedModel::Recorded { model, .. } if model == "claude-opus-5-5"),
                "{got:?}"
            );
            write(&path, &[line("the-source", "claude-sonnet-5")]);
            let got = recorded_model(
                &session(Tool::Claude, SID, "2026-12-16T00:00:00Z"),
                Some(&launch),
                &repo,
                &env(home.path(), &[]),
            );
            assert!(matches!(got, RecordedModel::Unknown { .. }), "{got:?}");
        }

        #[test]
        fn grok_is_read_from_its_events_and_opencode_is_unknown() {
            let home = tempfile::tempdir().unwrap();
            let history = home
                .path()
                .join("grok/sessions/g")
                .join(SID)
                .join("chat_history.jsonl");
            write(
                &history.with_file_name("events.jsonl"),
                &[
                    serde_json::json!({"type": "turn_started", "ts": "2026-12-15T02:10:03Z",
                    "session_id": SID, "model_id": "grok-4.7"})
                    .to_string(),
                ],
            );
            let mut bound = session(Tool::Grok, SID, "2026-12-15T00:00:00Z");
            bound.transcript = Some(history.to_string_lossy().into_owned());
            let got = recorded_model(&bound, None, home.path(), &env(home.path(), &[]));
            assert!(
                matches!(&got, RecordedModel::Recorded { model, .. } if model == "grok-4.7"),
                "{got:?}"
            );
            let got = recorded_model(
                &session(
                    Tool::OpenCode,
                    "ses_8f2a1b3c4d5e6f70",
                    "2026-12-15T00:00:00Z",
                ),
                None,
                home.path(),
                &env(home.path(), &[]),
            );
            assert_eq!(
                got,
                RecordedModel::Unknown {
                    why: "OpenCode keeps no record clank reads".into()
                }
            );
        }

        /// Lines are found whole across the reader's chunks, and a line cut
        /// by the search limit is not read.
        #[test]
        fn the_last_line_is_found_across_chunks_and_never_cut() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("r.jsonl");
            let big = "x".repeat(150 << 10);
            let lines = [
                r#"{"model":"first"}"#.to_string(),
                format!(r#"{{"model":"spans","pad":"{big}"}}"#),
                format!(r#"{{"pad":"{big}"}}"#),
            ];
            write(&path, &lines);
            let read = |line: &str| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()?
                    .get("model")?
                    .as_str()
                    .map(str::to_string)
            };
            assert_eq!(
                last_line(&path, u64::MAX, read).unwrap().as_deref(),
                Some("spans")
            );
            let limit = (lines[2].len() + 1 + 1000) as u64;
            assert_eq!(last_line(&path, limit, read).unwrap(), None);
        }
    }
}
