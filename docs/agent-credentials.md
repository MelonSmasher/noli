# What an agent can reach

An agent in Noli is the vendor's own client, Claude Code, Codex, Antigravity or OpenCode, running as your user. The commands it runs (shell commands, scripts, tests) run with your user's permissions. This page says which sign-in material those commands can see and how long it works.

## What does Noli keep from agents?

- **Refresh tokens.** The long-lived part of a sign-in stays in Noli's vault on the server. A session gets only an access token, which expires. Noli renews it between turns; a running turn keeps the token it started with.
- **Your shell's sign-in for the agent's own vendor.** Claude Code starts without your `ANTHROPIC_*` and `CLAUDE_*` variables, Codex without `OPENAI_*` and `CODEX_*`, and Antigravity without `GEMINI_API_KEY` and the `GOOGLE_*` sign-in variables, so each runs on the account Noli chose. Other vendors' variables stay for your own tools, so a Claude Code agent can still read an `OPENAI_API_KEY` from the environment Noli was started in.
- **Your forge tokens, in a bound project.** When a project or host is bound to a GitHub or GitLab account, `GH_TOKEN`, `GITHUB_TOKEN`, `GITLAB_TOKEN` and their kin are removed, and `gh`, `glab` and `git` use that account's access-only profile.

## What can an agent read?

Measured from a shell command each agent ran during a turn:

| Agent                   | What its commands can read                                                    | How long it works                              |
| ----------------------- | ----------------------------------------------------------------------------- | ---------------------------------------------- |
| Claude Code             | Nothing of the sign-in: Claude Code keeps its token from the commands it runs | —                                              |
| Codex                   | `auth.json` in the account's Codex home, with the access token                | About 10 days                                  |
| Antigravity             | The token file in the account's profile, with the access token                | About an hour                                  |
| `gh`, `glab` (bound)    | The account's profile, with the access token                                  | GitHub: until revoked. GitLab: about two hours |
| OpenCode                | Its endpoint's API key, in the `NOLI_OC_KEY` environment variable             | Until you revoke it                            |
| Any agent on an API key | The key                                                                       | Until you revoke it                            |
| Any agent, with Docker  | The Docker engine's socket or pipe, which is root on the host                 | While your user can open it                    |

## Is that a security boundary?

No. The boundary is your user account. A command an agent runs can read any file your user can read, including Noli's own data directory and its vault, and can reach your desktop's keyring. What Noli does limits what a careless agent leaks; it does not stop an agent that goes looking. Docker is the same: Noli gives each thread its own socket (on Windows, a local port and a key), which records what the thread makes and checks what it asks for, but that is attribution and guardrails, not a sandbox; an agent can still open the engine's own socket or pipe. To contain an agent, run Noli as a separate user, or in a container or virtual machine.

## What if an agent leaks a token?

Revoke the sign-in or key in the vendor's account settings, then sign the account in again in **Settings → Providers** (or **Settings → Source control** for GitHub and GitLab).
