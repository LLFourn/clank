# remote-keychain-hang: a pending keychain prompt must never take the remote down

## What happened (5 Dec, live, diagnosed by the clank-wr controller)

Repo `~/src/frostsnap/.clank/worktrees/electrum-settings-hang`, TUI owner pid 60904. Its remote was
On, with a trycloudflare URL. But:

- `clank remote link` failed every time with `could not mint a login link: deadline has elapsed`;
- the public URL timed out (curl HTTP 000), and so did `http://127.0.0.1:<web port>/login` from the
  Mac itself, so the tunnel was not at fault;
- cycling the remote off/on changed nothing.

`sample` of the server process (`clank-web-cloudflare`, a child of the TUI) showed one tokio worker
stuck, the same in every sample:

```
host::route  (GET /token)
 -> door::Door::token_for_session
  -> Door::with_store(reads_token = true)   holds ~/.clank/remote.lock (flock) + user-config transact
   -> Door::migrate
    -> secret::Keychain<SecurityFramework>::read
     -> security_framework get_generic_password -> SecItemCopyMatching -> ... mach_msg (securityd)
```

`SecurityAgent` was running: a macOS "allow access to this keychain item" dialog was waiting for
LLFourn, who was away from the Mac. `lsof` showed the server holding `~/.clank/remote.lock`.
The server binary had just been replaced by the v0.4.0 install. An unsigned cargo build gets a new
code identity, so the keychain item's ACL no longer trusts it and the first read asks.

So one browser tab with a session called `GET /token`, and from then on:

1. **The TUI cannot mint links.** `Door::mint_shared` needs the same user-level flock, which is held
   across a read waiting on a human. Every `clank remote link` waits for the deadline. Any other
   repo's remote on this machine blocks on the same lock too.
2. **The server stops answering.** The keychain read and the flock are blocking calls made on a
   tokio worker inside the request handler. With that worker stuck, new connections, local or
   tunneled, got no response. A second sample taken during a pending local request showed no
   thread handling it at all.
3. **Nothing says why.** `clank remote status` reports `On` and a URL, and the link error names a
   deadline, not the keychain.

Check all of this against the code; don't take my reading of the stacks as given.

## Amendment (5 Dec): drop the macOS Keychain

LLFourn decided, after reading what PR #14 did, to remove the macOS Keychain store for the remote
token rather than build around it. Clank, its remote and every agent run as the same Unix user, so
the Keychain adds no boundary; it only adds a prompt that can hang the remote. This replaces the
original cache-around-the-keychain design.

## The invariant

A request to the remote, and the owner's link and status operations, never wait on a human. No
lock is held across anything that can, and no blocking store I/O runs on the server's async runtime.

## What to build

- On macOS the remote token lives in the same owner-only (0600) token file every other platform
  uses. The Keychain backend goes, and no normal path reads the Keychain.
- The token stays out of the general user config and out of every log, as #14 made it. #14's other
  changes stay: the SECURITY.md threat model, fenced third-party GitHub text, the token leaving the
  config. Docs that describe the Keychain say the file store instead.
- **Existing Keychain-backed installs:** never read the Keychain, since the read is what prompts.
  Deleting the item would prompt too, so leave it. With no token file, mint a fresh token into the
  file; sessions opened under the old token are signed out, and the remote says plainly to reconnect
  with `clank remote link`. A different migration needs an argument in the report, and nothing may
  wait on a prompt.
- Any remaining blocking store work in request handlers (the flock, file reads) goes through
  `spawn_blocking` or equivalent, so one stuck call cannot stall the server.
- Keep the guarantee that a session checked and the token handed out cannot straddle a rotation
  (`token_for_session`'s doc).

## Tests

- On macOS the default store is the file store.
- Migration: a home with no token file mints one; sessions from before are not admitted, and the
  remote's status tells the owner to reconnect.
- A blocked store call in one handler does not stop other requests on a single-worker runtime.
- Rotation: a session revoked by rotation never receives the new token.
- `cargo clippy` clean and the crate's tests pass. Run the existing tunnel/remote tests that cover
  the code changed, and name them in the report.

## Rules

- This repo's normal workflow applies: one plan commit through the review gate, then a PR, landed
  by rebase.
- Comments explain WHY, never WHAT: delete any comment the code already says, and keep only
  rationale, constraints, hazards and rejected alternatives.
- Do not restart, cycle or touch the live remote of `electrum-settings-hang`, or any other running
  TUI's remote. LLFourn has not approved it.
- Never print, log or commit a login link, a token or keychain contents.
- When the plan lands, report to the clank-wr controller with
  `clank send --repo ~/src/clank-wr --to claude -F <file>`: the commits, the model chosen, the
  tests, the migration chosen and why, and the reviewer's verdict.
