# Remote architecture

Each connection joins a client to one environment over HTTP and WebSocket. Direct access and Noli
Mesh change how the client reaches the server; they do not introduce a different execution model.

## Identity is independent of the route

- An environment keeps its ID across restarts and endpoint changes. Repository identity can
  correlate clones across environments (preferring `upstream` for PR features, grouping forks by
  `origin`), but work never silently crosses environments.
- [Environment ID initialization](../../apps/server/src/environment/ServerEnvironment.ts) publishes
  atomically and retains repair state so concurrent initializers choose the same winner; do not
  sweep that recovery state as temp cleanup.
- **Routes are untrusted hints.** Only the connecting client can prove reachability. Never fall back
  to loopback when a shareable endpoint is unavailable (loopback names the client's own machine).
  Verify a direct or learned route answers as the expected environment before sending credentials,
  and never let a token paired over HTTPS downgrade to plain HTTP.
- Pull request routing trust covers the saved route set: adding or changing a route revokes trust;
  reordering does not.

## Peer links

A [peer link](../../apps/server/src/peer/PeerLinks.ts) lets one environment's agents work in another
by signing in to the target's `/mcp` as an ordinary OAuth client (`noli-peer-link`). The receiving
side lists and revokes it in Sharing & access like any other session, and owns its expiry/renewal.

- **Mode ceilings always narrow.** Forwarded calls carry the calling agent's modes in
  `Noli-Mode-Limit`, which the receiving `/mcp` can only intersect downward with the link's approved
  access.
- **Non-full-access links are fenced by `linkOrigin`.** Threads launched by a peer link (and their
  derived forks, subagents, and spawned threads) carry an immutable `linkOrigin` stamp enforced in
  shared access rules ([`mcp/linkOrigin.ts`](../../apps/server/src/mcp/linkOrigin.ts)). Below full
  access, linked work can mutate only threads with the same origin, cannot touch projects, settings,
  scheduled tasks, or further links, and skips project setup scripts and worktree layout commands
  (in a project that declares a layout, a worktree launch or handoff for such a thread fails;
  restoring a missing folder brings back plain checkouts). Full-access links are not fenced because
  their agents already run as the receiving OS user. Being unfenced only answers who asked: a
  layout command still runs only with a person's approval of its text, and for an agent only from
  a thread in Full access, both checked in
  [`TaskFolders`](../../apps/server/src/workspace/TaskFolders.ts) at every run.
- **Namespace idempotency keys.** All callers on the linking side share one session on the receiving
  side, so idempotency keys must be hashed with the caller's namespace before forwarding.
- **Clients read linked threads as standard thread streams.**
  [`PeerThreadRelay`](../../apps/server/src/peer/PeerThreadRelay.ts) proxies the same stream format
  read-only so there is no second transcript schema to maintain.
- **A link to a paired server names its Mesh instance (`mesh://<instance>`), not a port.** The
  linking server resolves its own Mesh forward port on every use, since that port changes on
  restart. Over the Mesh ingress the receiving server admits the link's MCP session besides the
  controller's own Mesh session, and opens only `/mcp` and the OAuth steps a link's sign-in takes.
  A link session issued over the ingress is bound to the controller that signed in (a signed
  claim) and refused from any other.

## Thread references are grants, not links

A thread reference lets the agent of one thread read another thread's history, on this machine or
a paired one, without a peer link or pairing. The source machine issues a grant
([`ThreadReferences`](../../apps/server/src/references/ThreadReferences.ts)) for exactly one
destination thread; a Mesh peer without such a grant is refused.

- **The grant counts only once its message reached the agent.** It becomes usable when a message
  in the destination thread carrying its `referenceId` reached the provider; an unsent grant
  expires after ten minutes. Revocation is final and cancels reads in flight.
- **The source re-checks every request.** The requesting helper must be the grant's destination
  machine (the helper pins that identity), the source thread must still exist and not be archived,
  and the controller that asked must still be on the same pairing generation. A new generation
  revokes every grant that controller issued.
- **Requests arrive on their own socket.** The helper relays them to
  [`MeshContextIngress`](../../apps/server/src/mesh/MeshContextIngress.ts) on
  `mesh-ingress.sock.context`, which serves four scoped operations (inspect, check, confirm, read)
  and nothing else of the server. Histories travel in chunks under the helper's response cap,
  checked by digest, bounded in total.
- **Grants are per machine pair.** They live in the fleet database but never enter the fleet
  journal. Clients and servers send reference calls only to environments that advertise
  `threadReferences` and helpers that report `context_api`.

## Editors and SSH reach a paired machine through this one

"Open in editor" for a workspace on a paired machine runs on this machine's own server, never on
the paired one, which would open the editor on its own desktop. This server keeps a managed
OpenSSH alias per paired machine ([`MeshSsh`](../../apps/server/src/mesh/MeshSsh.ts)) whose
ProxyCommand is `noli mesh ssh-proxy`, so the editor's SSH runs over the helper's `ssh_dial` and
never names an address. The host key comes from the helper's `ssh_info` and is never re-pinned.
A chat-only grant refuses SSH; that is not a lost pairing, so it never asks to pair again. The
helper enforces SSH, but terminals, files and previews reach the server as RPCs, so its session
for a chat-only controller also leaves out those scopes
([`meshControllerScopes`](../../apps/server/src/mesh/MeshSessions.ts)).

## Desktop previews tunnel loopback

A desktop webview for a remote environment keeps `localhost` URLs and tunnels loopback connections
through `/api/preview/tunnel` on the environment's own origin:

- **Fixed SOCKS5 proxy, not PAC.** Chromium ignores PAC scripts for loopback hosts. Use a fixed
  proxy that routes only loopback through the tunnel (excluding link-local addresses) and never
  falls back directly—a failed or disabled tunnel must error rather than silently load the
  reviewer's own localhost.
- **Media tickets and local-owner check.** Desktop main holds no environment credentials, so the
  renderer supplies a media ticket per connection (also tracking route switches). Because Chromium
  cannot authenticate to SOCKS5 and a forwarded port is a plain local port, on Linux and macOS both
  listeners serve only connections the system attributes to the current OS user (`/proc/net/tcp`
  on Linux, `lsof` on macOS), and a connection whose owner cannot be read is refused. On Windows
  the listeners do not check the owner.

## Remote servers outlive clients

Remote servers outlive client releases. Clients negotiate features via advertised capabilities
rather than assuming version parity. A Mesh controller sends its protocol range with
`POST /api/mesh/session`; with no version in common the server issues no session and answers
`client_update_required` or `server_update_required`, which the client shows as version skew.
`/api/mesh/update` stays unversioned so the side that is behind can still be updated.
