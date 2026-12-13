# Account spikes (M0)

Scripts for spikes S1, S2, S9, S14 and S15 of [the port plan](../PORT-PLAN.md#15-spikes-to-run-in-m0). The owner signs in once; every experiment after that runs unattended from the private vault.

`s16-opencode.mjs` (spike OC-S1, OpenCode qualification) needs no account: it runs the pinned OpenCode 2.x against a loopback mock endpoint in a private network namespace, under `strace`, and runs unattended.

- State: `~/.cache/noli-t3-prototype/spikes/` (`tools/` pinned clients, `vault/` one 0600 file per account, `profiles/` scratch homes). Nothing outside it is read or written.
- Evidence: `.noli-prototype/evidence/spikes/<spike>-<UTC>.json` (not committed).
- Clients run from scratch environments: private `HOME`, `XDG_*`, `TMPDIR` and runtime dir, `DBUS_SESSION_BUS_ADDRESS` pointed at a dead socket in it, no provider variables, updaters and telemetry off. Sessions get the access token only; only `lib.mjs`'s refresh, in its own profile, ever uses a refresh token.
- Pins live in `lib.mjs` (`PINS`). `node lib.mjs install` installs them and prints their versions.

## Owner checklist

Run everything from the repository root after `source .noli-prototype/env.sh`.

| #   | Where                                                                                                                   | Run                                                                                                                                                                                 | Time   |
| --- | ----------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------ |
| 1   | Linux machine                                                                                                           | `node .noli-prototype/spikes/signin.mjs`: five steps, each one link and one paste. Claude B must be a different Claude account than A. The API key is optional; press Enter to skip | 10 min |
| 2   | Linux machine                                                                                                           | `node .noli-prototype/spikes/s1-claude.mjs --force-refresh`                                                                                                                         | 3 min  |
| 3   | Linux machine                                                                                                           | `node .noli-prototype/spikes/s2-codex.mjs --force-refresh`                                                                                                                          | 3 min  |
| 4   | Linux machine                                                                                                           | `node .noli-prototype/spikes/s9-antigravity.mjs`                                                                                                                                    | 4 min  |
| 5   | Linux machine                                                                                                           | `node .noli-prototype/spikes/s14-judge.mjs`                                                                                                                                         | 10 min |
| 6   | Linux machine                                                                                                           | `node .noli-prototype/spikes/s15-credential-reach.mjs`                                                                                                                              | 3 min  |
| 7   | Linux machine                                                                                                           | `node .noli-prototype/spikes/s9-antigravity.mjs --export /tmp/agy-token.json`, then copy that file and `s9-second-machine.mjs` to the Mac                                           | 1 min  |
| 8   | Mac (Apple silicon)                                                                                                     | `node s9-second-machine.mjs agy-token.json` within the hour; paste its one JSON line back; delete both token copies                                                                 | 3 min  |
| 9   | Linux machine, once the replaced tokens have expired (S1 and S2 print the time; Claude's is hours, Codex's may be days) | Rerun steps 2 and 3 without `--force-refresh` so the expired-token checks (S1 c2, S2 2) run                                                                                         | 5 min  |

Steps 2 to 6 and 9 need no owner input and can run from an agent once step 1 is done.

## Only the owner can

1. Approve each sign-in in a browser and paste the code back (step 1).
2. Choose a second Claude account for account B.
3. Provide an Anthropic API key, if S1's mixed-session check is wanted.
4. Enable device-code sign-in for Codex in ChatGPT's security settings, if ChatGPT refuses the code (or rerun that step with `--codex-browser` on a machine with a browser).
5. Verify a new Google account for Antigravity, if Google asks during sign-in.
6. Carry the token file to the Mac and run step 8 there.

## S4: `gh` and `glab` in private profiles (`s4-forge.mjs`)

Tests PORT-PLAN.md §15 S4: no keyring or D-Bus use (C1), the access-only profile works (C2), the refresh profile rotates the GitLab token (C3). Clients are pinned gh 2.107.0 and glab 1.138.0 (linux-amd64, verified against each release's checksum file) under `tools/{gh,glab}/<version>/`.

1. `node .noli-prototype/spikes/s4-forge.mjs install` installs and verifies both clients.
2. Owner: `node .noli-prototype/spikes/s4-forge.mjs signin --github`, then enter the printed code at the printed URL.
3. Owner: `node .noli-prototype/spikes/s4-forge.mjs signin --gitlab <host> --web` (browser on this machine; `--device` for remote, `--pat` to paste a token; only OAuth can pass C3).
4. `node .noli-prototype/spikes/s4-forge.mjs run` writes `evidence/spikes/s4-<UTC>.json` and exits 0 only if C1–C3 pass. It writes rotated GitLab tokens back to `vault/gitlab-<label>.json`.

C1 runs every call under `strace -f -e trace=connect,execve` with `DBUS_SESSION_BUS_ADDRESS` set to a dead socket in a private runtime dir: when unset, the D-Bus client gh and glab use for the keyring falls back to `/run/user/<uid>/bus`, the user's real session bus.
