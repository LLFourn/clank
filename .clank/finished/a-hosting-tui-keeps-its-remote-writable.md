# a-hosting-tui-keeps-its-remote-writable
# A TUI hosting the remote keeps it working across an install

## Why

Found 18 Dec while diagnosing LLFourn's failed phone sends. A TUI hosting the remote defers its
own replacement after an install (`status_tui` `restart_breaks(hosting_remote, …)` →
`Hosting::Someone`), so the remote and its URL survive. But every send through it calls
`upgrade::writing()` (`web/mod.rs` `say_with`, `pane_input::say_to_pane_for_tool`), which refuses
once a newer build is installed. So an install leaves the remote up and its chat dead: every send is
refused, and through the tunnel the refusal shows as Cloudflare's 502 page. Deferring the restart
and refusing the writes contradict each other: the person is kept on a page that can no longer do
its main job.

## Change

Pick one coherent model and make the other half follow from it (justify the choice):
- (a) the hosting TUI hands over: it restarts onto the new build and its remote comes back on, with
  the page told and a fresh link path for the person (quick tunnels change URL; a named tunnel
  keeps it), or
- (b) writes the remote serves on behalf of a person keep working on the old build until the
  person restarts, while monitor-owned/shared-state writes stay refused, with the page showing the
  "newer clank installed · restart to upgrade" state and what restart will cost.
Whichever it is, the page must never show a working composer whose sends are all refused.

## Tests

In-process: a hosting TUI after an install either replaces itself (a) or serves a say (b); the page
shows the state. No live tunnel or TUI.
