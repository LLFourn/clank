use super::*;

fn label() -> AgentLabel {
    AgentLabel::parse("claude").unwrap()
}

/// A running loop is kept unless `--replace` says otherwise; ending one
/// removes the file and leaves nothing for status to show.
#[test]
fn set_keeps_a_running_loop_and_end_leaves_nothing() {
    let repo = tempfile::tempdir().unwrap();
    let who = label();
    set(repo.path(), &who, "# Watch CI\nremove when green", false).unwrap();
    let refused = set(repo.path(), &who, "other", false).unwrap_err();
    assert!(format!("{refused:#}").contains("--replace"), "{refused:#}");
    assert_eq!(
        read(repo.path(), &who).unwrap().as_deref(),
        Some("# Watch CI\nremove when green")
    );
    assert_eq!(shown(repo.path(), &who).as_deref(), Some("Watch CI"));

    set(repo.path(), &who, "watch deploys", true).unwrap();
    assert_eq!(
        read(repo.path(), &who).unwrap().as_deref(),
        Some("watch deploys")
    );

    assert_eq!(end(repo.path(), &who).unwrap(), "watch deploys");
    assert_eq!(read(repo.path(), &who).unwrap(), None);
    assert_eq!(shown(repo.path(), &who), None);
    assert!(!crate::agent_store::state::path(&agent_dir(repo.path(), &who)).exists());
}

/// A file deleted by hand ends the loop, and there is then none to end.
#[test]
fn a_hand_deleted_loop_is_ended() {
    let repo = tempfile::tempdir().unwrap();
    let who = label();
    set(repo.path(), &who, "watch CI", false).unwrap();
    std::fs::remove_file(path(repo.path(), &who)).unwrap();
    assert_eq!(shown(repo.path(), &who), None);
    assert!(end(repo.path(), &who).is_err());
}

/// `clank loop end` confirms with the reason given, never the
/// instruction, and refuses a blank one.
#[test]
fn the_end_confirmation_names_the_reason() {
    let who = label();
    assert_eq!(
        ended_message(&who, "  CI is green\n").unwrap(),
        "`claude`'s loop ended: CI is green"
    );
    assert!(ended_message(&who, " \n").is_err());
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
/// removes: never the replacement left running.
#[test]
fn an_end_racing_a_replacement_ends_the_loop_it_read() {
    let repo = tempfile::tempdir().unwrap();
    let who = label();
    set(repo.path(), &who, "A", false).unwrap();
    let (root, other) = (repo.path().to_path_buf(), who.clone());
    crate::agent_store::state::tests::interleave(move || {
        set(&root, &other, "B", true).unwrap();
    });
    assert_eq!(end(repo.path(), &who).unwrap(), "B");
    assert_eq!(read(repo.path(), &who).unwrap(), None);
}
