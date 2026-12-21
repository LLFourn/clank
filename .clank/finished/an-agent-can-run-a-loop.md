# an-agent-can-run-a-loop
# An agent can run a loop

## Why

LLFourn (2026-12-21): "I want to make the concept of a loop. It's a bit like a plan that can never be
finished and it's not committed. ... it can go onto any agent but it replaces their other role.
Effectively the loop just wakes up that agent any time they try to yield with the loop instruction.
They can only turn it off by putting auto mode off or removing their loop (a loop will have some
conditions under which it can be removed usually e.g. task is done)."

Follow-up: "they have to attend if there's something they are waiting on obviously ... It's just a
file in the agents directory. LOOP.md - if it exists it's running. Should be able to add via cli.
Obviously other things like messages/events for the agent take precedence over the loop."

## The model

- A loop is `.clank/agents/<label>/LOOP.md`. It exists ⇒ the loop is running; deleting it ends it.
  `.clank/agents/` is already gitignored, so a loop is never committed. The file is the one source
  of truth: no copy of "this agent has a loop" in the roster, config or monitor state that could
  disagree with it.
- The body is the loop instruction, including the conditions under which the agent may remove it
  (e.g. "remove this loop when the migration is done").
- While LOOP.md exists it replaces the agent's role for wake purposes: a master's plan gate, a
  reviewer's review items and standby's items do not fire. When it is removed, the agent's role
  resumes unchanged (the role itself is never rewritten).
- Wake: whenever the agent yields with nothing else owed, the stop hook / wait delivers the loop item
  carrying LOOP.md's current text (re-read each time, so edits take effect on the next wake and the
  instruction survives compaction).
- Precedence: messages, events, block answers and anything else addressed to the agent are delivered
  ahead of the loop item, exactly as they are ahead of role work today. The loop item is the lowest
  priority wake the agent has.
- Waiting. Two different things must not be confused:
  - **The delivery carrier** — a synchronous Stop (Claude/Codex stop hook, a parked Stop) or a
    tool's automatic hand-off wait (agy/Grok `clank wait`). This is how the loop item reaches the
    agent; it never suppresses the loop.
  - **Declared waiting** — live attendance (`clank attend`) or an explicit `clank wait` the agent
    ran on events or a time limit (`--event`, `--for`, …). While one is live the loop does not fire;
    when it ends (event, timeout, attended work finishing) the agent is woken for that, and its next
    yield fires the loop.
  Run-ended notices and attendance check-ins are delivered ahead of the loop, like other owed items.
  Nothing polls (I10): the loop is delivered only at a yield.
- Repetition is the point. A loop item presents the same text on every yield, so it is exempt from
  the unchanged-work repeat escalation (wake_repeat) however many turns it runs, and it is never a
  reason for recovery to type into an agent: it is delivered only at a yield, never into a busy turn.
- Ownership. The monitor owns reading LOOP.md and admitting the loop item; hooks stay messengers
  (I4). The monitor learns of LOOP.md appearing, changing and disappearing through the existing
  filesystem watch of the agent directory, not by polling (I10), and reads it off the serve loop
  (I9). If the wake item is new on the wire, the monitor protocol moves (I8). `clank loop set/end`
  write the file; nothing else is told.
- Auto mode off suspends the loop (it does not fire) without deleting LOOP.md; auto back on resumes
  it.

## CLI

- `clank loop set [--agent <label>] (-m <text> | <name from .clank/drafts/>)` writes LOOP.md
  (defaulting to the calling agent, like other per-agent commands); refuses to overwrite without
  `--replace`.
- `clank loop show [--agent <label>]` prints it; `clank loop end [--agent <label>] -m <why>` removes it
  and records which condition the agent says was met (kept where status / the TUI can show the last
  ended loop and its reason; a hand-deleted file ends it too, with no reason).
- Follow the naming, `--agent` and session-identity conventions of the existing per-agent commands;
  the skills (clank-master / reviewer / standby) learn that a loop overrides the role while it runs,
  and how to end one.

## Surfaces

- `clank status`, the TUI and the remote show an agent's running loop (first line of the
  instruction) in place of its role's work, and a loop ended with its reason.
- The remote can set and end a loop for an agent (person action) — only if it falls out of the same
  CLI core cheaply; otherwise leave it for a follow-up and say so.

## Acceptance

- A loop agent that yields with nothing owed is woken with LOOP.md's current text; editing the file
  changes the next wake; deleting it stops the wakes and the role's own items resume.
- A message, event or block answer pending for that agent is delivered before the loop item.
- Delivery through a synchronous Stop and through an automatic hand-off wait (agy/Grok) both carry
  the loop item; neither counts as declared waiting.
- Live attendance or an explicit event/time wait holds the loop until it completes; the next yield
  then fires the loop. Run-ended notices and attendance check-ins arrive before the loop item.
- A loop running past the normal repeat threshold is never escalated as unchanged work, and a busy
  agent mid-turn is never typed into because of its loop.
- Auto mode off: no loop wake, file kept; on again: wakes resume.
- No polling; the timed_wait_boundary and related gates stay green.
- In-process tests only (no spawning the clank binary), mutation-checked. Targeted tests only.
