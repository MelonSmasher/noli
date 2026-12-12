# Antigravity sign-in, preserved from Noli

Noli's Antigravity work was never pushed. This directory keeps it so the port can use it. [PORT-PLAN.md](../../PORT-PLAN.md), section 5.6, says how the fork adopts it.

## Where it came from

- Repository `MelonSmasher/noli`, branch `noli/a188f49abd4f`, commit `c04397ef9d3065ed68c68eecc2ea0c8eb104c134`.
- 12 commits, made on 2026-12-10 and 2026-12-11, on top of `staging` commit `1d1ffec978a80ed3bd2775a09be25bfb00a133e5`.
- Licence: MIT, as Noli. Copyright (c) 2026 Alex Markessinis.
- The copied files are byte-for-byte what the branch holds. Do not edit them here. Port from them.

## What is here

| File | From the branch | Why it is kept |
|---|---|---|
| `noli-antigravity-c04397e.bundle` | All 12 commits | Restores the whole branch, including the app screens and Rust tests not copied below |
| `src/provider/native_cli/antigravity.mjs` | `crates/noli-gateway/src/provider/native_cli/antigravity.mjs` | The worker. Sign-in, export, import, refresh, quota and discovery are in it |
| `tests/native_cli/antigravity.test.mjs` | `crates/noli-gateway/tests/native_cli/antigravity.test.mjs` | Its tests, run against a stand-in for the client |
| `provider_cli_updates/antigravity.rs` | `crates/noli-server/src/provider_cli_updates/antigravity.rs` | Install rules: Google's manifest, SHA-512, archive checks |
| `gateway-auth.patch` | A diff of six Rust files against the branch's base | Credential format, refresh timing, worker host, quota groups, the sign-in option |
| `docs/official-antigravity-client.md` | `docs/gateway/inventory.md`, lines 281 to 434 | The boundary, the known gaps and the client internals relied on |
| `docs/antigravity-prompt.md` | `docs/gateway/antigravity-prompt.md` | How Google refuses passages of a system prompt, and how that was found |

## Restore the branch

In a clone of `MelonSmasher/noli` that has `staging`:

```sh
git fetch <this directory>/noli-antigravity-c04397e.bundle \
  'refs/heads/noli/a188f49abd4f:refs/heads/antigravity-official-client'
```

SHA-256 of the bundle: `ecf49c548de87e9d92cde3d720b05f5c1e187ad6a22390719eaa1a2411bfd015`.

## Run the tests

```sh
cd .noli-prototype/reference/antigravity
node --test tests/native_cli/antigravity.test.mjs
```

There are 24 tests. They need a Node with `node:sqlite`, use a stand-in client and make no network call. All 24 passed from this directory on Node 26.13.1.

## What to port

The sign-in half of `antigravity.mjs`:

| Part | Lines | What it does |
|---|---|---|
| `nativeEnv` | 185-198 | Private `HOME`, ambient Google variables removed, file token storage on, the client's updater off |
| Token file and `requireAccess` | 499-501, 624-637 | Where the sign-in is stored, its shape, and the rule that an access-only profile never renews |
| `run` | 639-674 | Runs one client command with output and time bounds |
| `verification`, `usage` | 676-699 | Reads quota; recognises Google's account-verification link |
| `login`, `loginInput` | 1163-1226 | `login --no-browser`: publish the Google link, accept one pasted code, wait for verification |
| `refresh` | 1227-1254 | Mark the token expired, let the client renew through a quota read, confirm the token changed |
| `credentials`, `importCredentials` | 1255-1275 | Export the token file; import it, without the refresh token unless this machine owns refresh |

Tests to carry with it, by name:

- `sign-in publishes only the Google authorization link, accepts one pasted code and waits for account verification`
- `a rejected code fails sign-in and cancellation stops the native process`
- `only the refresh owner holds the refresh token and renewal is the client's own exchange`
- `malformed credentials and a client without the required protocol are refused`

## What not to port

The model-call gate, the loopback tool server, the history replay and Noli's own system prompt for these models. They exist because Noli ran its own agent and used this client only for inference. In the fork the client is the agent.

## What was run against a real account

From the reports of the thread that did the work, with client 1.5.28 and 1.5.29 on a Google AI Pro plan:

| Checked | Result |
|---|---|
| Sign-in through the worker, and again through a release build of the server with its vault | Completed |
| A profile holding the access token only | Inference worked |
| Renewal, twice | A new access token each time, valid for 60 minutes; the refresh token did not change |
| Credentials carried to a second machine | Not run |
| Sign-in from the app's own screen | Not run |
