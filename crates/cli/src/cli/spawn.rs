//! `clank spawn <dir>` — start a clean-room team in a new repository.
//!
//! The clean room: the new repository receives the seed files, the brief
//! and the master's description, and nothing else of the caller's. Not its
//! session binding or transcript (the master starts a fresh session), and
//! not its roster, plans, queue or config. A library agent's launch and
//! initial prompt are how that agent is configured, so they come with it.
//!
//! The order is forced. Everything that can be refused is checked before
//! the destination is touched: the destination itself, the seeds, the
//! master's settings, git's identity, who the caller is and where replies
//! go. The scaffold and seeds are then committed, so the team starts on a
//! clean tree whose HEAD is its baseline; the master is rostered and
//! briefed; the caller's attendance is armed; and only then is the team
//! opened, so nothing it does can come before the mark it is attended from.
//!
//! A spawn that stops part way is finished by running it again. Its record,
//! `.clank/spawn.json`, is written before the repository exists, and holds a
//! digest of the request and the handle the brief is queued under. A rerun
//! of the same request resumes, each step skipping what is already done,
//! and the brief is queued under that handle at most once; a different
//! request for the same directory is refused. The record is read and
//! written only under `.clank/spawn.lock`, held for the whole run, so two
//! spawns of one directory never both start it fresh. The record is also
//! how `clank close --rm` knows clank made the repository.

use std::path::{Path, PathBuf};

use anyhow::Context;
use clank_core::ids::AgentLabel;
use clank_core::turn_policy::Until;
use clank_core::wait::MessageReplyRoute;

use super::SpawnArgs;
use super::attend::NotDone;
use super::monitor::Control;
use super::teams_config::{AgentDescription, RosterRole};
use crate::agent_env::{Ambient, Identity};
use crate::git_io::Ident;
use crate::inbox::Sender;

pub async fn run(args: SpawnArgs) -> anyhow::Result<()> {
    let spawn = prepare(
        &args,
        &crate::agent_env::Process,
        crate::git_io::committer_ident,
    )?;
    carry_out(
        &spawn,
        async |parent: &Path, control| super::attend::submit(parent, control).await,
        super::open_zellij::run,
        super::open_zellij::in_session(),
    )
    .await
}

/// What `clank spawn` made at a repository, and how far it got.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Record {
    /// The digest of the request that made it.
    pub(crate) request: String,
    /// The handle its brief is queued under, chosen before it is.
    pub(crate) brief: String,
    #[serde(default)]
    pub(crate) briefed: bool,
    /// The seed commit, once made.
    #[serde(default)]
    pub(crate) base: Option<String>,
    /// The branch the seed commit was made on, by its full name.
    #[serde(default)]
    pub(crate) branch: Option<String>,
}

fn record_path(repo: &Path) -> PathBuf {
    repo.join(".clank").join("spawn.json")
}

/// The record `clank spawn` left at `repo`, if it left one.
pub(crate) fn load_record(repo: &Path) -> anyhow::Result<Option<Record>> {
    let path = record_path(repo);
    match std::fs::read(&path) {
        Ok(raw) => {
            Ok(Some(serde_json::from_slice(&raw).with_context(|| {
                format!("parsing `{}`", path.display())
            })?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading `{}`", path.display())),
    }
}

fn save_record(repo: &Path, record: &Record) -> anyhow::Result<()> {
    let path = record_path(repo);
    std::fs::create_dir_all(path.parent().expect("has a parent"))?;
    super::remote_control::write_atomic(&path, record)
        .with_context(|| format!("writing `{}`", path.display()))
}

/// A spawn checked in full: nothing in it can be refused once the
/// destination is written.
pub(crate) struct Spawn {
    dest: PathBuf,
    master: AgentLabel,
    desc: AgentDescription,
    seeds: Vec<Seed>,
    brief: String,
    from: Option<Sender>,
    route: Option<MessageReplyRoute>,
    /// Who attends the team, or why nobody does.
    attendant: Result<Attendant, String>,
    until: super::AttendUntil,
    expect: std::time::Duration,
    no_open: bool,
    ident: Ident,
    digest: String,
}

struct Seed {
    name: String,
    bytes: Vec<u8>,
}

struct Attendant {
    parent: PathBuf,
    label: AgentLabel,
    session: clank_core::SessionId,
}

/// Check `args` as run in `env`, with `ident` saying who git would commit
/// as in a directory: the spawn, or why it must not start.
pub(crate) fn prepare(
    args: &SpawnArgs,
    env: &dyn Ambient,
    ident: impl FnOnce(&Path) -> anyhow::Result<Ident>,
) -> anyhow::Result<Spawn> {
    let cwd = env
        .cwd()
        .ok_or_else(|| anyhow::anyhow!("the working directory cannot be read"))?;
    let (dest, resume) = destination(&cwd.join(&args.dir))?;
    let (master, desc) = master_of(args, env.home().as_deref())?;
    let seeds = seeds(&cwd, &args.seeds)?;
    let brief = match args.brief.as_path() {
        p if p == Path::new("-") => super::send::body_of(&[], Some(p))?,
        p => super::send::body_of(&[], Some(&cwd.join(p)))?,
    };
    let ident = ident(dest.parent().filter(|_| !dest.is_dir()).unwrap_or(&dest))?;
    let caller = caller(&cwd, env)?;
    let reply_to = args
        .reply_to
        .clone()
        .or_else(|| caller.as_ref().map(|(_, label)| label.to_string()));
    let route = super::send::reply_route(env, reply_to.as_deref(), args.reply_repo.as_deref())?;
    let from = super::send::sender_in(env);
    let attendant = match caller {
        None => Err("no agent runs this command, so nobody attends the team".to_string()),
        Some((parent, label)) => match super::attend::session_in(&parent, &label, env)? {
            Some(session) => Ok(Attendant {
                parent,
                label,
                session,
            }),
            None => Err(format!(
                "`{label}` runs in no session and has none bound, so it cannot attend the team"
            )),
        },
    };
    if let (Ok(a), super::AttendUntil::Reply) = (&attendant, args.until) {
        let to_you = route
            .as_ref()
            .is_some_and(|r| r.agent == a.label && r.repo == a.parent);
        anyhow::ensure!(
            to_you,
            "`--until reply` waits for the team to message you, `{}`, but its replies go {}; \
             give `--until commit` or `--until finished` instead",
            a.label,
            match &route {
                Some(r) => format!("to `{}` in {}", r.agent, r.repo.display()),
                None => "nowhere".into(),
            }
        );
    }
    let digest = digest(
        &master,
        &desc,
        &seeds,
        &brief,
        route.as_ref(),
        from.as_ref(),
    )?;
    if let Some(record) = &resume {
        anyhow::ensure!(
            record.request == digest,
            "{} was spawned by a different request (another master, seed, brief or reply \
             route); rerun that one to finish it, or remove it with `clank close --repo {} --rm`",
            dest.display(),
            crate::shell_quote::shell_quote(&dest.display().to_string())
        );
    }
    Ok(Spawn {
        dest,
        master,
        desc,
        seeds,
        brief,
        from,
        route,
        attendant,
        until: args.until,
        expect: args.expect,
        no_open: args.no_open,
        ident,
        digest,
    })
}

/// Where the team goes, canonical, and the record of an earlier spawn
/// there to resume. Refused: a path that is not a directory, a directory
/// holding anything clank did not spawn, and one inside another
/// repository, whose work tree it would clutter.
fn destination(given: &Path) -> anyhow::Result<(PathBuf, Option<Record>)> {
    let shown = given.display();
    let dest = match std::fs::symlink_metadata(given) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (given.parent(), given.file_name()) else {
                anyhow::bail!("{shown} names no directory to create");
            };
            let parent = dunce::canonicalize(parent).map_err(|e| {
                anyhow::anyhow!("{shown} cannot be created: {}: {e}", parent.display())
            })?;
            anyhow::ensure!(parent.is_dir(), "{} is not a directory", parent.display());
            parent.join(name)
        }
        Err(e) => anyhow::bail!("{shown} cannot be read: {e}"),
        Ok(meta) if !meta.is_dir() => {
            anyhow::bail!("{shown} is taken: it is not a directory. Nothing was written.")
        }
        Ok(_) => dunce::canonicalize(given)?,
    };
    let resume = match dest.is_dir() {
        true => load_record(&dest)?,
        false => None,
    };
    if resume.is_none() && dest.is_dir() && std::fs::read_dir(&dest)?.next().is_some() {
        anyhow::bail!(
            "{} is taken: it holds files `clank spawn` did not put there. Name a new or empty \
             directory. Nothing was written.",
            dest.display()
        );
    }
    let probe = match dest.is_dir() {
        true => dest.clone(),
        false => dest.parent().expect("made from a parent").to_path_buf(),
    };
    match crate::git_io::discover(&probe) {
        crate::git_io::Discovery::Absent => {}
        crate::git_io::Discovery::WorkTree(root)
            if resume.is_some() && dunce::canonicalize(&root).ok().as_ref() == Some(&dest) => {}
        crate::git_io::Discovery::WorkTree(root) => anyhow::bail!(
            "{} is inside the repository {}; a team needs a repository of its own, so put it \
             outside. Nothing was written.",
            dest.display(),
            root.display()
        ),
        crate::git_io::Discovery::Bare(dir) => anyhow::bail!(
            "{} is inside the bare repository {}. Nothing was written.",
            dest.display(),
            dir.display()
        ),
        crate::git_io::Discovery::Failed(why) => anyhow::bail!(
            "whether {} is inside a repository cannot be told ({why}). Nothing was written.",
            dest.display()
        ),
    }
    Ok((dest, resume))
}

/// The master's label and description, refused unless its tool can start
/// with them.
fn master_of(
    args: &SpawnArgs,
    home: Option<&Path>,
) -> anyhow::Result<(AgentLabel, AgentDescription)> {
    let parse = |raw: &str, what: &str| {
        AgentLabel::parse(raw).map_err(|e| anyhow::anyhow!("invalid {what} `{raw}`: {e}"))
    };
    let pin = (args.model.clone(), args.effort.clone());
    let (named, desc) = match (&args.agent, args.tool) {
        (Some(name), _) => {
            let name = parse(name, "--agent")?;
            let desc = super::agent::pinned_library_description(home, &name, pin)?;
            (name, desc)
        }
        (None, Some(tool)) => {
            let tool = clank_core::Tool::from(tool);
            let desc = AgentDescription {
                tool,
                launch: super::agent::build_launch(
                    None,
                    args.tool_args.clone(),
                    Default::default(),
                    pin.0,
                    pin.1,
                ),
                initial_prompt: None,
            };
            (parse(tool.as_str(), "tool name")?, desc)
        }
        (None, None) => anyhow::bail!("name the master: --agent <name> or --tool <tool>"),
    };
    let label = match &args.label {
        Some(raw) => parse(raw, "--label")?,
        None => named,
    };
    super::agent::launchable(desc.tool, desc.launch.as_ref())?;
    Ok((label, desc))
}

/// Each seed's name and contents. Refused: anything but a readable file,
/// two seeds with one name, and a name the repository's own machinery
/// owns.
fn seeds(cwd: &Path, given: &[PathBuf]) -> anyhow::Result<Vec<Seed>> {
    let mut out: Vec<Seed> = Vec::new();
    for path in given {
        let path = cwd.join(path);
        let shown = path.display();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow::anyhow!("seed {shown} has no usable file name"))?;
        anyhow::ensure!(
            name != ".git" && name != ".clank",
            "seed {shown} would land on the repository's own `{name}`"
        );
        anyhow::ensure!(
            !out.iter().any(|s| s.name == name),
            "two seeds are named `{name}`, and each lands at the root under its own name"
        );
        anyhow::ensure!(path.is_file(), "seed {shown} is not a file");
        let bytes = std::fs::read(&path).map_err(|e| anyhow::anyhow!("seed {shown}: {e}"))?;
        out.push(Seed {
            name: name.to_string(),
            bytes,
        });
    }
    Ok(out)
}

/// The agent running this command and the repository it runs in, or
/// `None` for a person, or a process in no repository.
fn caller(cwd: &Path, env: &dyn Ambient) -> anyhow::Result<Option<(PathBuf, AgentLabel)>> {
    let Ok(parent) = super::resolve_cwd_repo(cwd) else {
        return Ok(None);
    };
    Ok(match crate::agent_env::identify_in(&parent, env)? {
        Identity::Absent => None,
        Identity::Agent(label) => Some((parent, label)),
    })
}

/// What identifies a request: everything that reaches the new repository.
/// Attendance and opening are left out, so a rerun may change them.
fn digest(
    master: &AgentLabel,
    desc: &AgentDescription,
    seeds: &[Seed],
    brief: &str,
    route: Option<&MessageReplyRoute>,
    from: Option<&Sender>,
) -> anyhow::Result<String> {
    let asked = serde_json::json!({
        "master": master.as_str(),
        "desc": desc,
        "seeds": seeds
            .iter()
            .map(|s| (s.name.as_str(), blake3::hash(&s.bytes).to_hex().to_string()))
            .collect::<Vec<_>>(),
        "brief": brief,
        "route": route.map(|r| (r.repo.display().to_string(), r.agent.as_str())),
        "from": from.map(|s| (s.label.as_str(), s.repo.display().to_string())),
    });
    Ok(blake3::hash(&serde_json::to_vec(&asked)?)
        .to_hex()
        .to_string())
}

/// Make `spawn`'s team, attend it through `arm` and open it through `open`
/// when `in_zellij`. A failure names what already exists.
pub(crate) async fn carry_out<F: std::future::Future<Output = anyhow::Result<()>>>(
    spawn: &Spawn,
    arm: impl AsyncFnOnce(&Path, Control) -> Result<String, NotDone>,
    open: impl FnOnce(super::OpenArgs) -> F,
    in_zellij: bool,
) -> anyhow::Result<()> {
    let mut done = Vec::new();
    steps(spawn, &mut done, arm, open, in_zellij)
        .await
        .map_err(|e| match done.is_empty() {
            true => e,
            false => e.context(format!(
                "stopped part way, with {}. Run the same command again to finish it: nothing \
                 done is done twice",
                done.join("; ")
            )),
        })
}

async fn steps<F: std::future::Future<Output = anyhow::Result<()>>>(
    spawn: &Spawn,
    done: &mut Vec<String>,
    arm: impl AsyncFnOnce(&Path, Control) -> Result<String, NotDone>,
    open: impl FnOnce(super::OpenArgs) -> F,
    in_zellij: bool,
) -> anyhow::Result<()> {
    let dest = &spawn.dest;
    let shown = dest.display();
    let (_claim, mut record) = claim(spawn)?;
    if crate::git_io::discover(dest) == crate::git_io::Discovery::Absent {
        crate::git_plumbing::init_repo(dest)?;
    }
    let setup = super::init::setup_repo_support(dest)?;
    eprintln!("set up clank in {shown}: {}", setup.summary());
    done.push(format!("the repository {shown}"));

    let base = match crate::git_io::rev_parse_head(dest)? {
        Some(head) => record.base.clone().unwrap_or_else(|| head.to_string()),
        None => commit_seeds(spawn)?,
    };
    if record.base.as_deref() != Some(base.as_str()) {
        record.base = Some(base.clone());
        record.branch = crate::git_io::current_branch_at(dest)?.map(|b| format!("refs/heads/{b}"));
        save_record(dest, &record)?;
    }
    done.push(format!("its seed commit {}", &base[..base.len().min(12)]));

    let rostered = crate::agent_store::repo_config::read(dest)?
        .and_then(|roster| roster.agents.get(&spawn.master).map(|a| a.role))
        == Some(RosterRole::Master);
    if !rostered {
        super::agent::add_first_master(dest, &spawn.master, spawn.desc.clone())?;
    }
    done.push(format!("`{}` its master", spawn.master));

    if !record.briefed {
        crate::inbox::deliver_once(
            dest,
            &spawn.master,
            &record.brief,
            spawn.from.as_ref(),
            &crate::age::now_rfc3339(),
            &spawn.brief,
            spawn.route.as_ref(),
        )?;
        record.briefed = true;
        save_record(dest, &record)?;
    }
    let replies = match &spawn.route {
        Some(r) => format!(", replies to `{}` in {}", r.agent, r.repo.display()),
        None => String::new(),
    };
    eprintln!(
        "briefed `{}` (message {}){replies}",
        spawn.master, record.brief
    );
    done.push(format!("the brief queued for `{}`", spawn.master));
    println!("{shown}");

    match &spawn.attendant {
        Ok(attendant) => {
            let said = attend(spawn, attendant, arm).await?;
            eprintln!("{said}");
            done.push(format!(
                "`{}` attending it until {}",
                attendant.label,
                Until::from(spawn.until).as_str()
            ));
        }
        Err(why) => eprintln!("not attended: {why}"),
    }

    if super::fork::should_open(in_zellij, spawn.no_open) {
        request_start(spawn)?;
        open(super::OpenArgs {
            repo: Some(dest.clone()),
            fork: None,
            pr: None,
            all: false,
            print: false,
        })
        .await
        .context("opening the team failed")?;
    } else if !spawn.no_open {
        eprintln!(
            "open it with: clank open --repo {}",
            crate::shell_quote::shell_quote(&shown.to_string())
        );
    }
    Ok(())
}

/// Record that the master's first start is asked for, before the team is
/// opened to run it: a pane that never runs `clank agent start` then fails
/// that start, as one that launches replaces it with its own. A master
/// already bound was started before, and the opening may run nothing new.
fn request_start(spawn: &Spawn) -> anyhow::Result<()> {
    if !super::agent::checks_in_at_start(spawn.desc.tool)
        || crate::agent_store::binding(&spawn.dest, &spawn.master)?.is_some()
    {
        return Ok(());
    }
    crate::agent_store::request_start(
        &spawn.dest,
        &spawn.master,
        spawn.desc.tool,
        time::OffsetDateTime::now_utc(),
    )
    .map(drop)
    .context("recording the master's start as asked for")
}

/// Take `spawn`'s destination: its lock, held until the returned file is
/// dropped, and, read while it is held, the record of the same request to
/// resume, or a new record where the destination is still empty. Two
/// spawns checked before either began serialize here, so the second
/// resumes the first rather than briefing again; a destination another
/// request, or anything else, took since it was checked is refused.
fn claim(spawn: &Spawn) -> anyhow::Result<(std::fs::File, Record)> {
    let _permit = crate::upgrade::writing()?;
    let dest = &spawn.dest;
    let made_dest = match std::fs::create_dir(dest) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(e) => return Err(e).with_context(|| format!("creating {}", dest.display())),
    };
    let clank = dest.join(".clank");
    let made_clank = !clank.exists();
    std::fs::create_dir_all(&clank)?;
    let lock_path = clank.join("spawn.lock");
    let lock = crate::agent_store::exclusive_lock(&lock_path)?;
    match load_record(dest)? {
        Some(record) if record.request == spawn.digest => return Ok((lock, record)),
        Some(_) => anyhow::bail!(
            "{} was taken by a different spawn after this one was checked; nothing of it was \
             changed",
            dest.display()
        ),
        None => {}
    }
    let names = |dir: &Path| -> anyhow::Result<Vec<std::ffi::OsString>> {
        Ok(std::fs::read_dir(dir)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<Result<_, _>>()?)
    };
    if names(dest)? != [".clank"] || names(&clank)? != ["spawn.lock"] {
        if made_clank {
            drop(lock);
            let _ = std::fs::remove_file(&lock_path);
            let _ = std::fs::remove_dir(&clank);
        }
        if made_dest {
            let _ = std::fs::remove_dir(dest);
        }
        anyhow::bail!(
            "{} was filled after this spawn was checked, by something other than `clank \
             spawn`. Nothing was written.",
            dest.display()
        );
    }
    let record = Record {
        request: spawn.digest.clone(),
        brief: crate::inbox::mint_id(),
        briefed: false,
        base: None,
        branch: None,
    };
    save_record(dest, &record)?;
    Ok((lock, record))
}

/// Write the seeds and commit them with the scaffold: the team's baseline.
fn commit_seeds(spawn: &Spawn) -> anyhow::Result<String> {
    let _permit = crate::upgrade::writing()?;
    let mut paths = vec![".clank/.gitignore"];
    for seed in &spawn.seeds {
        std::fs::write(spawn.dest.join(&seed.name), &seed.bytes)
            .with_context(|| format!("writing seed `{}`", seed.name))?;
        paths.push(&seed.name);
    }
    let message = match spawn.seeds.len() {
        0 => "Start a clank team".to_string(),
        _ => format!(
            "Start a clank team from {}",
            spawn
                .seeds
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    crate::git_plumbing::commit_paths_as(&spawn.dest, &paths, &message, &spawn.ident)
}

/// Arm `attendant`'s attendance on the team through `arm`, marked where
/// the team stands now: its monitor's answer.
async fn attend(
    spawn: &Spawn,
    attendant: &Attendant,
    arm: impl AsyncFnOnce(&Path, Control) -> Result<String, NotDone>,
) -> anyhow::Result<String> {
    let child = super::attend_child::resolve(&attendant.parent, &spawn.dest)?;
    let mark = super::attend_child::mark(&attendant.parent, &attendant.label, &child)?;
    let args = super::AttendArgs {
        selector: None,
        child: Some(child.clone()),
        until: spawn.until,
        desc: None,
        expect: spawn.expect,
        clear: false,
        author: Some(attendant.label.to_string()),
        repo: Some(attendant.parent.clone()),
    };
    let control = super::attend::request(
        &args,
        &attendant.label,
        &attendant.session,
        Some(clank_core::turn_policy::ChildTarget {
            repo: child.display().to_string(),
            until: spawn.until.into(),
            mark,
        }),
    )?;
    arm(&attendant.parent, control)
        .await
        .map_err(|e| anyhow::anyhow!("attending it failed: {e}"))
}

#[cfg(test)]
#[path = "spawn_tests.rs"]
pub(crate) mod tests;
