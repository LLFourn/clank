//! An attendance on another repository: a child team the agent waits on.
//!
//! It is declared with where the child stood ([`ChildMark`]), so only what
//! happens after the declaration ends it: an old commit, an old finish or a
//! reply already in the inbox never does. Its end is an event the child's
//! repository shows, and stalls the child's own published state shows are
//! told to the agent while it stands; both reach the agent as messages in
//! its own inbox, written by whatever watches the child. Nothing here reads
//! the child: the watcher reduces what it sees to [`Stall`]s and an end.

use serde::{Deserialize, Serialize};

use crate::ids::{CommitSha, PlanKey};

/// The event in the child that ends the attendance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Until {
    /// The child's HEAD moves. A finish is a commit too, so this is the
    /// first progress of any kind.
    #[default]
    Commit,
    /// One of the child's agents messages this agent.
    Reply,
    /// A plan is finalized in the child.
    Finished,
}

impl Until {
    pub fn as_str(self) -> &'static str {
        match self {
            Until::Commit => "commit",
            Until::Reply => "reply",
            Until::Finished => "finished",
        }
    }
}

/// Where the child stood when the attendance was declared.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildMark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<CommitSha>,
    /// Every plan finalized in its history then, with its finalizing commit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished: Vec<(PlanKey, CommitSha)>,
    /// The handles of messages from the child already in the attending
    /// agent's inbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<String>,
}

/// The child an attendance watches, what ends it, and where it stood.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildTarget {
    /// The child's worktree, canonical.
    pub repo: String,
    pub until: Until,
    pub mark: ChildMark,
}

/// A message in the attending agent's inbox, as far as a reply is told
/// apart by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message<'a> {
    /// An agent sent it, rather than a person or clank itself.
    pub from_agent: bool,
    /// The worktree it was sent from.
    pub repo: Option<&'a str>,
    pub handle: &'a str,
}

impl ChildTarget {
    /// Whether `message` ends this attendance: it waits for a reply, one of
    /// the child's agents sent it from the child's worktree or one under it
    /// (a linked worktree of the child's), and it was not in the inbox when
    /// the attendance was declared.
    pub fn answered_by(&self, message: &Message<'_>) -> bool {
        self.until == Until::Reply
            && message.from_agent
            && message.repo.is_some_and(|repo| self.contains(repo))
            && !self.mark.replies.iter().any(|h| h == message.handle)
    }

    /// Whether `path` is the child's worktree or lies under it.
    pub fn contains(&self, path: &str) -> bool {
        std::path::Path::new(path).starts_with(&self.repo)
    }
}

/// One way the child is stuck, as its watcher saw it: `key` names the
/// episode, so it is told once for as long as it lasts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stall {
    pub key: String,
    pub line: String,
}

/// The stalls of `now` not yet told, and the keys told from here on: those
/// told before that still stand, and the new ones. A stall that clears and
/// comes back is a new episode, and is told again.
pub fn untold<'s>(told: &[String], now: &'s [Stall]) -> (Vec<&'s Stall>, Vec<String>) {
    let fresh: Vec<&Stall> = now.iter().filter(|s| !told.contains(&s.key)).collect();
    let mut keep: Vec<String> = now.iter().map(|s| s.key.clone()).collect();
    keep.sort();
    keep.dedup();
    (fresh, keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(until: Until, replies: &[&str]) -> ChildTarget {
        ChildTarget {
            repo: "/w/child".into(),
            until,
            mark: ChildMark {
                replies: replies.iter().map(|h| h.to_string()).collect(),
                ..ChildMark::default()
            },
        }
    }

    fn message<'a>(from_agent: bool, repo: &'a str, handle: &'a str) -> Message<'a> {
        Message {
            from_agent,
            repo: Some(repo),
            handle,
        }
    }

    /// A reply ends a reply attendance only when one of the child's agents
    /// sent it after the declaration: not a person, not clank's own notice,
    /// not another repo that shares a prefix, and not a message already
    /// waiting when it was declared.
    #[test]
    fn only_a_new_reply_from_the_childs_agents_ends_it() {
        let t = target(Until::Reply, &["old"]);
        assert!(t.answered_by(&message(true, "/w/child", "new")));
        assert!(
            t.answered_by(&message(true, "/w/child/.clank/worktrees/x", "new")),
            "a linked worktree of the child's is the child"
        );
        assert!(!t.answered_by(&message(true, "/w/child", "old")));
        assert!(!t.answered_by(&message(false, "/w/child", "new")));
        assert!(!t.answered_by(&message(true, "/w/children", "new")));
        assert!(!t.answered_by(&message(true, "/w/other", "new")));
        assert!(!t.answered_by(&Message {
            from_agent: true,
            repo: None,
            handle: "new"
        }));
        for until in [Until::Commit, Until::Finished] {
            assert!(
                !target(until, &[]).answered_by(&message(true, "/w/child", "new")),
                "{until:?} waits for its own event"
            );
        }
    }

    fn stall(key: &str) -> Stall {
        Stall {
            key: key.into(),
            line: format!("{key} is stuck"),
        }
    }

    /// A stall is told once while it lasts, and again only after it
    /// cleared.
    #[test]
    fn a_stall_is_told_once_per_episode() {
        let now = [stall("a"), stall("b")];
        let (fresh, told) = untold(&[], &now);
        assert_eq!(fresh.len(), 2);
        let (fresh, told) = untold(&told, &now);
        assert!(fresh.is_empty(), "{fresh:?}");
        let only_b = [stall("b")];
        let (fresh, told) = untold(&told, &only_b);
        assert!(fresh.is_empty());
        assert_eq!(told, vec!["b".to_string()]);
        let (fresh, _) = untold(&told, &now);
        assert_eq!(fresh, vec![&now[0]], "`a` cleared and came back");
    }

    #[test]
    fn the_default_is_the_first_commit() {
        assert_eq!(Until::default(), Until::Commit);
        let t: ChildTarget = serde_json::from_value(
            serde_json::json!({"repo": "/w/child", "until": "commit", "mark": {}}),
        )
        .unwrap();
        assert_eq!(t.mark, ChildMark::default());
    }
}
