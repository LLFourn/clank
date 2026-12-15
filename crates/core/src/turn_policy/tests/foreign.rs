//! Attending another repository: its declaration and renewal, and the
//! three ways it ends without the agent's clear.

use super::*;

const CHILD: &str = "/w/child";

fn target(until: Until) -> ChildTarget {
    ChildTarget {
        repo: CHILD.into(),
        until,
        mark: ChildMark {
            head: Some(crate::ids::CommitSha::parse("abc1234").unwrap()),
            replies: vec!["old".into()],
            ..ChildMark::default()
        },
    }
}

fn attend_child(name: &str, target: ChildTarget) -> Event {
    Event::Attend(AttendRequest::Child {
        session: session(),
        name: name.into(),
        desc: None,
        expect: 10 * MINUTE,
        target,
    })
}

fn names(st: &SessionState) -> Vec<&str> {
    st.attendances.iter().map(Entry::name).collect()
}

fn attend_reply(out: Output) -> AttendReply {
    match out {
        Output::Attend(reply) => reply,
        other => panic!("{other:?}"),
    }
}

fn watch(st: &SessionState, i: usize) -> WatchId {
    st.children()[i].0
}

/// A renewal of the same child under the same name opens a new window and
/// takes the new end condition, keeping the mark it was declared with and
/// the stalls it has told: renewing never forgets a commit made since the
/// declaration. A new end is a new watch, so what the old one saw ends
/// nothing; a renewal of the same end keeps its watch. The same name on
/// another child is another entry with a watch of its own.
#[test]
fn a_renewal_keeps_the_mark_and_takes_the_new_end() {
    let s = session();
    let mut st = SessionState::new(s.clone());
    assert_eq!(
        attend_reply(st.step(
            attend_child(CHILD, target(Until::Commit)),
            &facts(T0, &s, &[])
        )),
        AttendReply::Accepted
    );
    let first = watch(&st, 0);
    assert!(st.child_told(first, vec!["block/q".into()]));
    assert_eq!(
        attend_reply(st.step(
            attend_child(CHILD, target(Until::Commit)),
            &facts(T0, &s, &[])
        )),
        AttendReply::Renewed
    );
    assert_eq!(watch(&st, 0), first, "the same end keeps its watch");
    let window = st.attendances[0].window.id;
    let renewed = ChildTarget {
        mark: ChildMark::default(),
        ..target(Until::Reply)
    };
    assert_eq!(
        attend_reply(st.step(attend_child(CHILD, renewed), &facts(T0 + MINUTE, &s, &[]))),
        AttendReply::Renewed
    );
    assert_eq!(st.attendances.len(), 1);
    let entry = &st.attendances[0];
    assert_ne!(entry.window.id, window, "a new expectation");
    let child = entry.child().unwrap();
    assert_eq!(child.until, Until::Reply);
    assert_eq!(child.mark, target(Until::Commit).mark, "the mark is kept");
    assert_eq!(st.children()[0].3, ["block/q".to_string()]);
    let second = watch(&st, 0);
    assert_ne!(second, first, "a new end is a new watch");
    assert!(!st.child_ended(first), "the old watch's end ends nothing");
    assert_eq!(st.attendances.len(), 1);

    let elsewhere = ChildTarget {
        repo: "/w/other".into(),
        ..target(Until::Commit)
    };
    assert_eq!(
        attend_reply(st.step(attend_child(CHILD, elsewhere), &facts(T0, &s, &[]))),
        AttendReply::Accepted
    );
    assert_eq!(st.children().len(), 2);
    assert_ne!(watch(&st, 1), second);
    assert!(st.child_ended(watch(&st, 1)));
    assert_eq!(st.children().len(), 1, "each ends on its own");
}

/// A cleared and redeclared attendance is watched afresh: the cleared
/// one's watch ends nothing.
#[test]
fn a_redeclaration_is_a_new_watch() {
    let s = session();
    let mut st = SessionState::new(s.clone());
    st.step(
        attend_child(CHILD, target(Until::Commit)),
        &facts(T0, &s, &[]),
    );
    let old = watch(&st, 0);
    st.step(
        Event::Attend(AttendRequest::Clear {
            session: s.clone(),
            which: Clearing::Named(CHILD.into()),
        }),
        &facts(T0, &s, &[]),
    );
    st.step(
        attend_child(CHILD, target(Until::Commit)),
        &facts(T0, &s, &[]),
    );
    assert_ne!(watch(&st, 0), old);
    assert!(!st.child_ended(old));
    assert!(!st.child_told(old, vec!["x".into()]));
    assert_eq!(st.children()[0].3, [] as [String; 0]);
}

/// A plain renewal by name (the check-in's own hint) renews a child
/// attendance's expectation and keeps its watch and description.
#[test]
fn a_plain_renewal_keeps_a_childs_watch_and_description() {
    let s = session();
    let mut st = SessionState::new(s.clone());
    st.step(
        Event::Attend(AttendRequest::Child {
            session: s.clone(),
            name: CHILD.into(),
            desc: Some("child until commit".into()),
            expect: MINUTE,
            target: target(Until::Commit),
        }),
        &facts(T0, &s, &[]),
    );
    let before = watch(&st, 0);
    assert_eq!(
        attend_reply(st.step(
            Event::Attend(AttendRequest::Declare {
                session: s.clone(),
                name: CHILD.into(),
                desc: Some(CHILD.into()),
                expect: 2 * MINUTE,
            }),
            &facts(T0 + MINUTE, &s, &[])
        )),
        AttendReply::Renewed
    );
    assert_eq!(st.attendances.len(), 1);
    assert_eq!(st.attendances[0].desc, "child until commit");
    assert_eq!(st.attendances[0].window.expect, 2 * MINUTE);
    assert_eq!(watch(&st, 0), before);
}

/// A reply ends only the attendance that waits for one from its child;
/// one waiting for a commit stands, and so does a declaration.
#[test]
fn a_reply_ends_only_what_waits_for_it() {
    let s = session();
    let mut st = SessionState::new(s.clone());
    st.step(
        attend_child("replying", target(Until::Reply)),
        &facts(T0, &s, &[]),
    );
    st.step(
        attend_child("committing", target(Until::Commit)),
        &facts(T0, &s, &[]),
    );
    st.step(declare("sleeper"), &facts(T0, &s, &[]));
    let old = Message {
        from_agent: true,
        repo: Some(CHILD),
        handle: "old",
    };
    assert!(!st.replied(&[old]), "a message from before the declaration");
    let new = Message {
        handle: "new",
        ..old
    };
    assert!(st.replied(&[new]));
    assert_eq!(names(&st), ["committing", "sleeper"]);
    assert!(!st.replied(&[new]), "never twice");
}

/// The watcher's end removes exactly its own entry, and a stall it tells
/// is kept only while that entry stands.
#[test]
fn the_watchers_end_removes_only_its_entry() {
    let s = session();
    let mut st = SessionState::new(s.clone());
    st.step(
        attend_child("a", target(Until::Commit)),
        &facts(T0, &s, &[]),
    );
    st.step(
        attend_child("b", target(Until::Finished)),
        &facts(T0, &s, &[]),
    );
    let (a, b) = (watch(&st, 0), watch(&st, 1));
    assert!(st.child_ended(a));
    assert_eq!(names(&st), ["b"]);
    assert!(!st.child_ended(a), "already gone");
    assert!(!st.child_told(a, vec!["x".into()]));
    assert!(st.child_told(b, vec!["x".into()]));
}

/// While it stands, an attended child quiets work already received, as a
/// declaration does, and its end releases it: the agent's wake is the
/// child's event, never a repeat of what it already has.
#[test]
fn an_attended_child_quiets_received_work_until_it_ends() {
    let s = session();
    let a = owed("event:a", "read:a");
    let mut st = received_then(&s, &a, attend_child(CHILD, target(Until::Reply)));
    assert_eq!(
        verdict(st.step(stop(), &facts(T0 + MINUTE, &s, &a))),
        Verdict::Park
    );
    assert_eq!(
        st.recovery_quiet(&facts(T0 + MINUTE, &s, &a)),
        Some(Quiet::Attending)
    );
    assert!(st.replied(&[Message {
        from_agent: true,
        repo: Some(CHILD),
        handle: "new",
    }]));
    assert!(st.received.is_empty(), "what it quieted is released");
}

/// A new binding is another session: what the old one attended is gone.
#[test]
fn a_rebind_ends_every_attended_child() {
    let s = session();
    let mut st = SessionState::new(s.clone());
    st.step(
        attend_child(CHILD, target(Until::Commit)),
        &facts(T0, &s, &[]),
    );
    st.rebind(other_session());
    assert!(st.children().is_empty());
}

/// The entry survives a monitor restart whole: its child, end, mark and
/// told stalls.
#[test]
fn an_attended_child_is_restored_whole() {
    let s = session();
    let mut st = SessionState::new(s.clone());
    st.step(
        attend_child(CHILD, target(Until::Finished)),
        &facts(T0, &s, &[]),
    );
    st.child_told(watch(&st, 0), vec!["a/monitor".into()]);
    let json = serde_json::to_string(&st.persisted()).unwrap();
    let back = SessionState::restored(serde_json::from_str(&json).unwrap());
    assert_eq!(back.attendances, st.attendances);
}

/// A record from before watches had identities is given one each when
/// restored, none a window of its binding has had.
#[test]
fn a_record_without_watches_is_given_them() {
    let s = session();
    let mut st = SessionState::new(s.clone());
    st.step(
        attend_child("a", target(Until::Commit)),
        &facts(T0, &s, &[]),
    );
    st.step(
        attend_child("b", target(Until::Commit)),
        &facts(T0, &s, &[]),
    );
    let mut json = serde_json::to_value(st.persisted()).unwrap();
    for entry in json["attendances"].as_array_mut().unwrap() {
        entry["work"]["Foreign"]
            .as_object_mut()
            .unwrap()
            .remove("watch");
    }
    let back = SessionState::restored(serde_json::from_value(json).unwrap());
    let watches: Vec<WatchId> = back.children().iter().map(|c| c.0).collect();
    assert!(watches.iter().all(|w| *w > st.next_window), "{watches:?}");
    assert_ne!(watches[0], watches[1]);
}
