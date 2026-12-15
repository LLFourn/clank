//! `clank attend <name>` — declare work clank cannot observe, such as a
//! subagent, so work this agent has already been shown does not wake it
//! again meanwhile. New work still wakes it.
//!
//! A declaration takes effect at once. Where the harness's Stop lists its
//! background tasks (Claude, Grok) it resolves to the one live task whose
//! description is the name, and ends when a listing has neither that task
//! nor work it may have started. Elsewhere it stands until `--clear`. No turn start ends it, and
//! clank never reports the work finished. At `--expect`, a declaration
//! still standing is checked in on once.
//!
//! An agent may attend several things at once; each request adds an entry
//! or renews what already stands under that name (a run's `--desc`
//! included), and never touches another.
//!
//! `--child <dir>` attends another clank repository instead: the monitor
//! watches it, and the attendance ends with a message when `--until`
//! happens there after the declaration, or when it can no longer be
//! watched ([`super::attend_child`]). A renewal under the same name and
//! child keeps the mark it was declared with.

use super::{AttendArgs, resolve_repo};
use crate::cli::monitor::Control;
use clank_core::turn_policy::Clearing;

pub async fn run(args: AttendArgs) -> anyhow::Result<()> {
    let repo = resolve_repo(args.repo.as_deref())?;
    let label = match args.author.as_deref() {
        Some(raw) => clank_core::ids::AgentLabel::parse(raw)
            .map_err(|e| anyhow::anyhow!("invalid --author `{raw}`: {e}"))?,
        None => crate::agent_env::resolve_identity_from_env(&repo)?,
    };
    let session = session_of(&repo, &label)?;
    let child = match args.child.as_deref() {
        Some(raw) => {
            let child = super::attend_child::resolve(&repo, raw)?;
            let mark = match args.clear {
                true => Default::default(),
                false => super::attend_child::mark(&repo, &label, &child)?,
            };
            Some(clank_core::turn_policy::ChildTarget {
                repo: child.display().to_string(),
                until: args.until.into(),
                mark,
            })
        }
        None => None,
    };
    let control = request(&args, &label, &session, child)?;
    let said = submit(&repo, control)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    println!("{said}");
    Ok(())
}

/// The session the request speaks for: this process's own, or the
/// label's binding when it runs outside one.
pub(crate) fn session_of(
    repo: &std::path::Path,
    label: &clank_core::ids::AgentLabel,
) -> anyhow::Result<clank_core::SessionId> {
    session_in(repo, label, &crate::agent_env::Process)?.ok_or_else(|| {
        anyhow::anyhow!("no session is bound to `{label}`, so there is nothing to attend for")
    })
}

/// [`session_of`] for a process whose environment is `env`: `None` when
/// it runs in no session and `label` has none bound.
pub(crate) fn session_in(
    repo: &std::path::Path,
    label: &clank_core::ids::AgentLabel,
    env: &dyn crate::agent_env::Ambient,
) -> anyhow::Result<Option<clank_core::SessionId>> {
    if let Some((_, session)) = crate::agent_env::detect_session_in(env)? {
        return Ok(Some(session));
    }
    Ok(crate::agent_store::binding(repo, label)?.map(|s| s.id))
}

/// The request `args` make for `label`'s `session`, attending `child` when
/// they name one, or why it cannot be made. A child's own path names it
/// when `args` give no name.
pub(crate) fn request(
    args: &AttendArgs,
    label: &clank_core::ids::AgentLabel,
    session: &clank_core::SessionId,
    child: Option<clank_core::turn_policy::ChildTarget>,
) -> anyhow::Result<Control> {
    let author = label.to_string();
    let child_repo = child.as_ref().map(|c| c.repo.clone());
    let name = args
        .selector
        .as_deref()
        .map(str::trim)
        .or(child_repo.as_deref());
    if args.clear {
        let which = match name {
            None => Clearing::All,
            Some("") => anyhow::bail!("the name to clear is empty"),
            Some(name) => Clearing::Named(name.to_string()),
        };
        return Ok(Control::Clear {
            author,
            session: session.clone(),
            which,
        });
    }
    let Some(name) = name else {
        anyhow::bail!("name the work to attend, or `--clear` to stop attending");
    };
    if name.is_empty() {
        anyhow::bail!("the name to attend is empty");
    }
    let desc = args
        .desc
        .as_deref()
        .map(normalise_desc)
        .filter(|d| !d.is_empty());
    if let Some(target) = child {
        let desc = desc.unwrap_or_else(|| {
            let short = std::path::Path::new(&target.repo)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| target.repo.clone());
            format!("{short} until {}", target.until.as_str())
        });
        return Ok(Control::AttendChild {
            author,
            session: session.clone(),
            name: name.to_string(),
            desc: Some(desc),
            expect_ms: args.expect.as_millis() as u64,
            target,
        });
    }
    let desc = desc.unwrap_or_else(|| name.to_string());
    Ok(Control::Attend {
        author,
        session: session.clone(),
        name: name.to_string(),
        desc: Some(desc),
        expect_ms: args.expect.as_millis() as u64,
    })
}

/// Why the monitor did not carry out a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotDone {
    /// No monitor took the request, so nothing was recorded.
    NotTaken(String),
    /// The monitor refused it, and why.
    Refused(String),
}

impl std::fmt::Display for NotDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotTaken(why) => write!(
                f,
                "no monitor took the request ({why}), so nothing was recorded"
            ),
            Self::Refused(why) => f.write_str(why),
        }
    }
}

/// Hand `control` to the repo's monitor, starting one if none is running,
/// and give its answer.
pub(crate) async fn submit(repo: &std::path::Path, control: Control) -> Result<String, NotDone> {
    submit_by(repo, control, async |repo, who| {
        crate::cli::monitor::attach_or_spawn_with(repo, who, crate::cli::monitor::spawn_monitor)
            .await
    })
    .await
}

/// [`submit`], reaching the monitor through `attach`.
pub(crate) async fn submit_by(
    repo: &std::path::Path,
    control: Control,
    attach: impl AsyncFnOnce(
        &std::path::Path,
        crate::cli::monitor::Who,
    ) -> crate::cli::monitor::Attached,
) -> Result<String, NotDone> {
    let attached = attach(repo, crate::cli::monitor::Who::Control { request: control }).await;
    let mut conn = match attached {
        crate::cli::monitor::Attached::Shared(conn) => conn,
        crate::cli::monitor::Attached::Alone(why) => return Err(NotDone::NotTaken(why)),
    };
    let deadline = std::time::Instant::now() + crate::cli::monitor::ATTACH_BUDGET;
    match conn.note(deadline) {
        Ok(crate::cli::monitor::Note::Done { what }) => Ok(what),
        Ok(crate::cli::monitor::Note::Refused { why }) => Err(NotDone::Refused(why)),
        Ok(other) => Err(NotDone::NotTaken(format!("the monitor answered {other:?}"))),
        Err(e) => Err(NotDone::NotTaken(format!(
            "the monitor did not answer: {e}"
        ))),
    }
}

/// The value of `--expect`: clank's one duration grammar, and never
/// none. `0` reads as "no bound" in that grammar, and there is no such
/// attendance — an agent that wants to sleep through a hang can say
/// `24h` and be honest about it.
pub(crate) fn parse_expect(raw: &str) -> Result<std::time::Duration, String> {
    match crate::cli::wait::parse_duration_str(raw) {
        Ok(Some(d)) => Ok(d),
        Ok(None) => Err(
            "there is always a check-in; give a longer expectation instead (e.g. `--expect 2h`)"
                .into(),
        ),
        Err(e) => Err(e.to_string()),
    }
}

/// `--expect`'s own form of a duration, for messages that name one.
pub(crate) fn duration_arg(secs: u64) -> String {
    if secs > 0 && secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs > 0 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Collapse a description to the single terminal row it will be drawn
/// as: first line only, control bytes dropped, trimmed.
pub(crate) fn normalise_desc(raw: &str) -> String {
    raw.lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label() -> clank_core::ids::AgentLabel {
        clank_core::ids::AgentLabel::parse("claude").unwrap()
    }

    fn session() -> clank_core::SessionId {
        clank_core::SessionId::parse("sess-attend").unwrap()
    }

    fn args(name: Option<&str>, desc: Option<&str>) -> AttendArgs {
        AttendArgs {
            selector: name.map(str::to_string),
            expect: std::time::Duration::from_secs(300),
            desc: desc.map(str::to_string),
            clear: false,
            author: Some("claude".into()),
            repo: None,
            child: None,
            until: crate::cli::AttendUntil::Commit,
        }
    }

    fn attend(control: Control) -> (String, Option<String>, u64) {
        match control {
            Control::Attend {
                name,
                desc,
                expect_ms,
                ..
            } => (name, desc, expect_ms),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn work_is_declared_by_its_name() {
        let (name, desc, expect) = attend(
            request(
                &args(Some("capture-probe sleeper"), None),
                &label(),
                &session(),
                None,
            )
            .unwrap(),
        );
        assert_eq!(name, "capture-probe sleeper");
        assert_eq!(
            desc.as_deref(),
            Some("capture-probe sleeper"),
            "its name is its subject"
        );
        assert_eq!(expect, 300_000);
        let (_, desc, _) = attend(
            request(
                &args(Some("capture-probe sleeper"), Some("  probe run \n more")),
                &label(),
                &session(),
                None,
            )
            .unwrap(),
        );
        assert_eq!(desc.as_deref(), Some("probe run"), "normalised, not raw");
    }

    #[test]
    fn clearing_clears_everything_or_the_one_it_names() {
        let clear = |name: Option<&str>| {
            request(
                &AttendArgs {
                    clear: true,
                    ..args(name, None)
                },
                &label(),
                &session(),
                None,
            )
        };
        assert_eq!(
            clear(None).unwrap(),
            Control::Clear {
                author: "claude".into(),
                session: session(),
                which: Clearing::All,
            }
        );
        assert_eq!(
            clear(Some(" test run ")).unwrap(),
            Control::Clear {
                author: "claude".into(),
                session: session(),
                which: Clearing::Named("test run".into()),
            }
        );
        assert!(clear(Some("  ")).is_err());
        assert!(request(&args(None, None), &label(), &session(), None).is_err());
    }

    fn target(until: clank_core::turn_policy::Until) -> clank_core::turn_policy::ChildTarget {
        clank_core::turn_policy::ChildTarget {
            repo: "/w/team-a".into(),
            until,
            mark: Default::default(),
        }
    }

    /// A child is attended under its own path unless named, says what ends
    /// it in its description, and is cleared by the same default name.
    #[test]
    fn a_child_is_named_by_its_path_and_cleared_by_it() {
        use clank_core::turn_policy::Until;
        let control = request(
            &args(None, None),
            &label(),
            &session(),
            Some(target(Until::Reply)),
        )
        .unwrap();
        let Control::AttendChild {
            name,
            desc,
            expect_ms,
            target: sent,
            ..
        } = control
        else {
            panic!("{control:?}")
        };
        assert_eq!(name, "/w/team-a");
        assert_eq!(desc.as_deref(), Some("team-a until reply"));
        assert_eq!(expect_ms, 300_000);
        assert_eq!(sent, target(Until::Reply));
        let Control::AttendChild { name, .. } = request(
            &args(Some("team a"), Some("their release")),
            &label(),
            &session(),
            Some(target(Until::Commit)),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(name, "team a");
        assert_eq!(
            request(
                &AttendArgs {
                    clear: true,
                    ..args(None, None)
                },
                &label(),
                &session(),
                Some(target(Until::Commit)),
            )
            .unwrap(),
            Control::Clear {
                author: "claude".into(),
                session: session(),
                which: Clearing::Named("/w/team-a".into()),
            }
        );
    }

    /// `--repo` stays the repository whose agent attends; the child is its
    /// own flag, and `--until` means nothing without one.
    #[test]
    fn until_needs_a_child_and_defaults_to_a_commit() {
        use clap::Parser;
        #[derive(Parser, Debug)]
        struct T {
            #[command(flatten)]
            a: AttendArgs,
        }
        let t = T::try_parse_from(["t", "--child", "../team-a", "--repo", "."]).unwrap();
        assert_eq!(
            t.a.child.as_deref(),
            Some(std::path::Path::new("../team-a"))
        );
        assert_eq!(t.a.repo.as_deref(), Some(std::path::Path::new(".")));
        assert_eq!(t.a.until, crate::cli::AttendUntil::Commit);
        let t = T::try_parse_from(["t", "--child", "x", "--until", "finished"]).unwrap();
        assert_eq!(
            clank_core::turn_policy::Until::from(t.a.until),
            clank_core::turn_policy::Until::Finished
        );
        let err = T::try_parse_from(["t", "work", "--until", "reply"]).expect_err("refused");
        assert!(err.to_string().contains("--child"), "{err}");
    }

    /// A child must be another clank repository: this one, a directory
    /// outside git, or a repository no clank team works in is refused
    /// before anything is recorded.
    #[test]
    fn only_another_clank_repository_is_attended() {
        let parent = crate::cli::attend_child::tests::clank_repo();
        let err = crate::cli::attend_child::resolve(parent.path(), parent.path()).unwrap_err();
        assert!(err.to_string().contains("this repository"), "{err}");
        let bare = tempfile::tempdir().unwrap();
        crate::test_git::init(bare.path());
        let err = crate::cli::attend_child::resolve(parent.path(), bare.path()).unwrap_err();
        assert!(err.to_string().contains("no `.clank`"), "{err}");
        let plain = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(plain.path().join(".clank")).unwrap();
        let err = crate::cli::attend_child::resolve(parent.path(), plain.path()).unwrap_err();
        assert!(err.to_string().contains("not in a git repository"), "{err}");
        let child = crate::cli::attend_child::tests::clank_repo();
        assert_eq!(
            crate::cli::attend_child::resolve(parent.path(), child.path()).unwrap(),
            dunce::canonicalize(child.path()).unwrap()
        );
    }

    #[test]
    fn expect_parses_the_shared_grammar_and_defaults_to_five_minutes() {
        use clap::Parser;
        #[derive(Parser, Debug)]
        struct T {
            #[command(flatten)]
            a: AttendArgs,
        }
        let t = T::try_parse_from(["t", "br9711ewy"]).unwrap();
        assert_eq!(t.a.expect.as_secs(), 300);
        let t = T::try_parse_from(["t", "br9711ewy", "--expect", "2h"]).unwrap();
        assert_eq!(t.a.expect, std::time::Duration::from_secs(7200));
        let err = T::try_parse_from(["t", "br9711ewy", "--expect", "0"]).expect_err("refused");
        assert!(
            err.to_string().contains("--expect"),
            "names the flag: {err}"
        );
        assert!(
            err.to_string().contains("longer"),
            "and says what to do: {err}"
        );
        let err = T::try_parse_from(["t", "br9711ewy", "--expect", "soon"]).expect_err("refused");
        assert!(err.to_string().contains("--expect"), "{err}");
    }

    #[test]
    fn duration_arg_is_what_expect_parses_back() {
        for secs in [1, 59, 60, 90, 300, 3600, 7200, 86_400 * 2] {
            let arg = duration_arg(secs);
            assert_eq!(
                parse_expect(&arg).unwrap(),
                std::time::Duration::from_secs(secs),
                "{arg} round-trips"
            );
        }
    }
}
