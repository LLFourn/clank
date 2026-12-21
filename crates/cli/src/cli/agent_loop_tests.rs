use super::*;

fn label() -> AgentLabel {
    AgentLabel::parse("claude").unwrap()
}

/// A running loop is kept unless `--replace` says otherwise; ending one
/// removes the file and keeps its reason until the next loop starts.
#[test]
fn set_keeps_a_running_loop_and_end_keeps_its_reason_until_the_next() {
    let repo = tempfile::tempdir().unwrap();
    let who = label();
    set(repo.path(), &who, "# Watch CI\nremove when green", false).unwrap();
    let refused = set(repo.path(), &who, "other", false).unwrap_err();
    assert!(format!("{refused:#}").contains("--replace"), "{refused:#}");
    assert_eq!(
        read(repo.path(), &who).unwrap().as_deref(),
        Some("# Watch CI\nremove when green")
    );
    assert_eq!(
        Shown::of(repo.path(), &who).running.as_deref(),
        Some("Watch CI")
    );

    set(repo.path(), &who, "watch deploys", true).unwrap();
    assert_eq!(
        read(repo.path(), &who).unwrap().as_deref(),
        Some("watch deploys")
    );

    end(repo.path(), &who, "deploys green", 9).unwrap();
    assert_eq!(read(repo.path(), &who).unwrap(), None);
    assert_eq!(
        Shown::of(repo.path(), &who),
        Shown {
            running: None,
            ended: Some(Ended {
                instruction: "watch deploys".into(),
                reason: "deploys green".into(),
                at: 9,
            }),
        }
    );

    set(repo.path(), &who, "again", false).unwrap();
    std::fs::remove_file(path(repo.path(), &who)).unwrap();
    assert_eq!(
        Shown::of(repo.path(), &who),
        Shown::default(),
        "a later loop deleted by hand does not bring back the earlier one's end"
    );
}

/// A file deleted by hand ends the loop with no reason recorded.
#[test]
fn a_hand_deleted_loop_is_ended_with_no_reason() {
    let repo = tempfile::tempdir().unwrap();
    let who = label();
    set(repo.path(), &who, "watch CI", false).unwrap();
    std::fs::remove_file(path(repo.path(), &who)).unwrap();
    assert_eq!(Shown::of(repo.path(), &who), Shown::default());
    assert!(end(repo.path(), &who, "why", 1).is_err());
}

/// A drafts name is read from `.clank/drafts/<name>.md`; `-m` is used as
/// given.
#[test]
fn the_instruction_comes_from_m_or_a_draft() {
    let repo = tempfile::tempdir().unwrap();
    let drafts = repo.path().join(".clank/drafts");
    std::fs::create_dir_all(&drafts).unwrap();
    std::fs::write(drafts.join("ci-watch.md"), "watch CI").unwrap();
    let args = |name: Option<&str>, message: Option<&str>| super::super::LoopSetArgs {
        agent: None,
        name: name.map(str::to_string),
        message: message.map(str::to_string),
        replace: false,
    };
    let (text, draft) = instruction(repo.path(), &args(Some("ci-watch"), None)).unwrap();
    assert_eq!(text, "watch CI");
    assert_eq!(draft, Some(drafts.join("ci-watch.md")));
    let (text, draft) = instruction(repo.path(), &args(None, Some("inline"))).unwrap();
    assert_eq!((text.as_str(), draft), ("inline", None));
    assert!(instruction(repo.path(), &args(Some("missing"), None)).is_err());
}

/// Two sets that may not replace, the second landing between the first's
/// start and its taking the agent's lock: the second's loop stands and the
/// first is refused.
#[test]
fn of_two_racing_sets_only_one_finds_no_loop_running() {
    let repo = tempfile::tempdir().unwrap();
    let who = label();
    let (root, other) = (repo.path().to_path_buf(), who.clone());
    let raced = std::rc::Rc::new(std::cell::RefCell::new(None));
    let seen = raced.clone();
    crate::agent_store::state::tests::interleave(move || {
        *seen.borrow_mut() = Some(set(&root, &other, "B", false).is_ok());
    });
    let first = set(repo.path(), &who, "A", false);
    assert_eq!(*raced.borrow(), Some(true), "the racing set ran and won");
    assert!(first.is_err(), "{first:?}");
    assert_eq!(read(repo.path(), &who).unwrap().as_deref(), Some("B"));
}

/// A replacement landing while an end is starting is the loop the end
/// removes and records: never the replacement left running under the old
/// loop's ended record.
#[test]
fn an_end_racing_a_replacement_ends_the_loop_it_read() {
    let repo = tempfile::tempdir().unwrap();
    let who = label();
    set(repo.path(), &who, "A", false).unwrap();
    let (root, other) = (repo.path().to_path_buf(), who.clone());
    crate::agent_store::state::tests::interleave(move || {
        set(&root, &other, "B", true).unwrap();
    });
    let ended = end(repo.path(), &who, "done", 3).unwrap();
    assert_eq!(ended, "B");
    assert_eq!(read(repo.path(), &who).unwrap(), None);
    assert_eq!(
        Shown::of(repo.path(), &who).ended.map(|e| e.instruction),
        Some("B".to_string())
    );
}
