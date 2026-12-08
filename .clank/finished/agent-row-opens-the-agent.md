# agent-row-opens-the-agent
# Enter on an agent's row opens the agent, even while it asks

## Problem

In `clank tui`, Enter on an agent's panel row opens that agent's block
question whenever the agent has one pending (`agent_row_enter`,
`crates/cli/src/cli/status_tui/mod.rs`, via `block_page::from_agent`).
While an agent is blocked its own page is therefore unreachable: every
Enter on its row lands on the answer page. The user: "every time I press
enter it forces me to answer the block. The block should only be answered
specifically when the cursor goes over it."

A question already has its own place to be answered: Enter on any line of
the pending question in the log opens it (`block_page::from_log`). The
agent-row route is a second door that shadows the agent's page.

## Change

- `agent_row_enter` goes away: `PanelAction::OpenDetail(i)` always opens
  `Mode::AgentDetail { idx: i, sel: 0 }`.
- Delete `block_page::from_agent` and `Origin::Agent` (and the
  return-to-agent-row arm in the page's `back`), since the log is the
  page's only origin. If `Origin` is then a single variant, remove it
  rather than keep a one-armed enum.
- Replace the test `enter_on_an_asking_agents_row_opens_its_question`
  with one asserting Enter on an asking agent's row opens that agent's
  detail page and no block page.
- Update the README / book wording that says Enter on an asking agent's
  row opens its question (grep `asking agent` and `agent's row`).

## Out of scope

How the agent row LOOKS while asking (its indicator stays). The log path
is unchanged.

## Acceptance

- With a pending agent block, Enter on that agent's row shows the
  agent's detail page; Enter on the question's log line still opens the
  block page and answers only that ask.
- `cargo test -p clank --lib cli::status_tui` passes.
