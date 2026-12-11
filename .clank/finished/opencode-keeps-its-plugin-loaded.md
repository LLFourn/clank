# opencode-keeps-its-plugin-loaded
# An OpenCode agent keeps clank's plugin loaded while it waits

## Problem

In ~/docs/quantum, `kimi` (OpenCode 2.1.4, `--standalone`) stopped being
woken, and recovery reported "nudge refused: no helper was there to try".
OpenCode's log (`~/.local/share/opencode/log/opencode.log`) shows why:

```
07:51  kimi's last turn (clank send --master …, clank events ack …)
08:51:18 message="location services evicted" directory=/Users/llfourn/docs/quantum
08:51:18 message="watcher stopped" path=~/.config/opencode/plugin/clank.js
```

OpenCode 2.1.4 unloads a location's services, plugins included, after
`experimental.location_idle_timeout` (default "60 minutes") with no
session activity; per its schema, "Running sessions and background jobs
keep a location loaded. Set to false to never unload". Clank's parked
wait is a child of the plugin, not an OpenCode session or background job,
so an hour idle unloads the plugin and with it the wait and any recovery
helper. The same happened on 2026-12-10 04:57. The plugin reloads only
when something touches the location (the person typing did, at 07:30).

So every OpenCode agent left idle for an hour goes deaf, and recovery
cannot reach it either: both of clank's wake paths live in the plugin.

## Change

1. Every OpenCode launch clank composes (start, resume, fork-prepared
   launch; and the `opencode api` calls' backend env if config affects
   them) sets `experimental.location_idle_timeout` to `false`, through
   `OPENCODE_CONFIG_CONTENT`, merged into whatever the profile already
   puts there (kimi's profile sets `{"model":…}`; keep its keys, the
   profile wins on any key it sets itself). Verify against 2.1.4 that
   `OPENCODE_CONFIG_CONTENT` is honoured for `experimental` keys and that
   the setting reaches a `--standalone` pane's private server and a shared
   service started by it; record the evidence (fixture or recorded
   observation) in `docs/harness-support.toml`. If the env route does not
   reach the server that loads the plugin, find the route that does and
   say why.
   - The env is added where the OpenCode tool defaults are composed (where
     `OPENCODE_DISABLE_CLAUDE_CODE_SKILLS=1` is), so every launch path
     gets it; enumerate every caller of that composer and test each.
   - A profile whose `OPENCODE_CONFIG_CONTENT` is not a JSON object is
     left alone, and `clank agent start --print` / doctor says the agent
     will be unloaded after OpenCode's idle timeout.
2. `clank doctor`, for an OpenCode agent, reports whether its launch
   disables the idle unload.
3. A plugin unload must not read as an unexplained failure. Where the
   recovery outcome says no helper was there, and the agent is OpenCode,
   the status says the plugin is not loaded (OpenCode unloads idle
   locations) and that typing into the pane reloads it. Use whatever the
   monitor already knows (the plugin's last report, the helper's
   absence); no new polling.
4. README's OpenCode section states the idle unload and what clank does
   about it.

## Out of scope

Agents already running keep their current OpenCode config until
restarted; nothing restarts them. Reloading a plugin from outside a
`--standalone` pane (impossible: its server is private).

## Acceptance

- A composed OpenCode launch carries `location_idle_timeout: false`
  merged with the profile's own config, for every launch path.
- doctor reports it; the status for a helper-less OpenCode agent names
  the unload and the remedy.
- Tests for each touched module, then `cargo test -p clank --lib` with
  session identity vars cleared, and the source gates for touched files.
