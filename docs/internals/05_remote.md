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
A person starts it from an agent's card or Settings: someone who manages access on the linking
side, or, on a card, a full-control controller linking its own machine (below). The target
approves it by the linking machine's Mesh grant, not by a code (below).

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
  restart.
- **A full-control Mesh grant approves the link; there is no code.** Over the ingress the OAuth
  decision is `{ _tag: "mesh" }`, accepted only for a peer-link client whose controller holds a
  `control` or `control_fleet_sync` grant there ([`McpOAuth`](../../apps/server/src/auth/McpOAuth.ts)).
  A full-control controller can already run any command there, so the link adds no power; a
  chat-only grant cannot link. The session is signed with the controller and the grant's
  generation, which the helper's preface carries, and is accepted only over the ingress, from that
  controller, while the generation holds and the role stays full control
  ([`mcpSessionAdmitted`](../../apps/server/src/mesh/MeshIngress.ts)). Revoking or pairing again
  ends it; lowering the role suspends it. The receiving side's lasting control is the Mesh grant:
  revoking the session in Sharing & access does not stop that machine linking again.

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

## One machine, one set of grants

A machine paired both ways is reached over two fleet transports, `server.<id>` (this machine
dials it) and `controller.<id>` (it dials this machine). They are one machine: one pinned key
and one decision per domain.

- **The grant rows stay per transport and are kept equal.** Changing a grant writes every
  transport of the machine, including a direction not paired yet, so pairing it later cannot
  bring back a category turned off; only a transport pinned to a different key keeps its own
  rows. A transport new to a known machine copies its sibling's rows before any default is
  offered. Every reader therefore sees one decision without knowing about machines, and an
  older build reading the same database sees consistent grants, so a downgrade needs nothing.
- **A second transport cannot bring its own key.** Admission pins per machine: a transport whose
  key differs from its sibling's pin waits for approval and receives nothing, and approval names
  the waiting key the approver was shown and applies to the whole machine.

## Pairing your own machines shares everything

A new sync pairing grants all four categories, on each side by that side's own choice (owner,
2026-12-15): the server when it first admits a controller holding fleet sync, the dialing
machine after its first successful admission, which shows the server allows sync. Grants stay
local; no machine ever changes another's.

- **Pairings from before keep their choices.** `known_machines` records every sync pairing per
  direction from the first complete listing, plus every machine already pinned or granted. A
  helper that is not on and online lists nothing, even when it answers, so only a listing from an
  online helper counts and nothing is granted automatically until that baseline exists;
  otherwise a restart during an upgrade would widen sharing silently.
- **Forget means a fresh choice.** Forgetting or revoking a pairing makes that direction new;
  once the machine is gone both ways its grants go too, so pairing it again shares everything.
  A controller lowered to control-only is not forgotten and keeps its choices. This relies on an
  online helper listing every pairing it keeps, as `ssh.prune` already does: a listing that left
  one out would forget it and widen sharing when it returned.
- **A one-way Sign-ins grant splits renewal.** A sign-in takes the lease wherever it is made, but
  a renewer that does not receive this machine's `fleet.secrets` never sees the move, so both
  machines renew. Settings names that cause next to Sign in rather than relying on it.

## Sharing passes on through paired machines

Fleet sharing reaches a machine through any chain of paired machines that share the category,
not only machines paired directly. Each machine signs one replicated statement in `fleet.members`
([`FleetMembers`](../../apps/server/src/fleet/FleetMembers.ts)): the keys and names of the machines
it pairs with and, per machine, the categories it shares with it.

- **Trust follows the chain, category by category.** A machine accepts another machine's
  operations in a category when a machine it already accepts there names that machine for that
  category in its statement. Every hop must share the category. Settings, accounts, sign-ins and
  usage each follow their own chains.
- **Grounded, so unpairing holds.** A statement speaks only for its own author's pairings, and it
  counts only while its author is accepted. When a machine leaves every statement that named it,
  it is no longer accepted anywhere the chain led. Machines do not vouch for each other in a loop.
- **This machine's own decisions win.** A machine this one has pinned, whether paired now,
  unpaired, or waiting for a new key to be approved, is never accepted through a statement.
  Unpairing a machine here, or turning a category off for it, keeps it out here whatever other
  machines share with it.
- **Keys cannot be swapped.** A machine's author id is the hash of its key, so a statement can
  vouch for a machine but cannot give it another key.
- **One refresher per sign-in still.** Sign-ins are sealed for every machine accepted in
  `fleet.secrets`, including ones reached through others. A machine never takes over the refresh
  lease from a holder it is not paired with: it cannot reach that holder, so the holder would
  always look unreachable. The paired machine between them takes over if the holder fails. A
  sign-in is not a takeover: wherever it is made, that machine takes the lease and seals the new
  sign-in.
- **Older machines are left out, not broken.** `fleet.members` is sent only to a machine that
  advertised the `members` capability, because older codecs refuse the domain's name. A machine
  reached through others is accepted outside `fleet.members` only once its own statement arrives,
  so an older machine named by a newer one is never half accepted, with accounts but no sign-ins. A chain
  through an older machine does not pass anything on, and the peer row in Settings counts the
  machines whose accounts a paired machine holds but cannot pass on here.

## What a Mesh controller may do on the paired machine

A full-control controller runs that machine as if seated there: threads, terminals, files,
settings, its provider and forge accounts (add, sign in, remove) and its managed tools (install,
update, roll back). Accounts are not withheld because its terminal can already run any command
there. Who may reach that machine is not its to change: Mesh pairing and approval, fleet grants
and keys, peer links and Mesh status stay behind `access:write`, which no Mesh session holds
([`meshControllerScopes`](../../apps/server/src/mesh/MeshSessions.ts)). A chat-only controller
gets neither accounts nor tools.

An agent's link request on a thread there is the one exception, because a headless machine has
no one at it to answer. Any session that runs threads may decline it. A full-control controller
may answer it by linking that machine to the controller's own (`link-controller`): the answer
names no machine, and the server takes the target from the ingress peer, so a controller can
never extend that machine's reach to a third one. The consent that matters is the controller
machine's, and its owner gives it twice: only a session there with `access:write` gets the
controller's token (`/api/mesh/route`), and the link's sign-in there needs that machine's own
full-control grant to this one. The server refuses the answer at once, leaving the card open,
when this machine is not paired to the controller's machine, which also covers phones. The
controller cannot unlink here (`access:write`); the way out is on its own machine: revoke the
link's session in Sharing & access, or lower this machine's grant there.

The controller's loopback forward port carries its identity for any program on that machine, so
the controller's helper marks those streams forwarded and this server grants nothing on identity
alone over them: no session bootstrap, update, fleet replication, or peer-link approval and token
(one list in [`layerIngressGate`](../../apps/server/src/mesh/http.ts), checked again in each
handler). The controller's own server reaches those over direct helper dials. A forwarded
connection is still that controller's, so it keeps every other controller limit and works only
with a token it already holds. The controller's clients always arrive forwarded, so a
`link-controller` answer is accepted there: the session token it carries is what proves the
controller machine's owner, not the identity. The mark needs Mesh Core 0.2.0-rc.8 on both
machines: an older helper on either side leaves the port as it was. So a server whose helper
reported at least that version when it started puts `forwardedGuard` in its session grant, and a
client whose port any app on its device can open (the phone) forwards only on such a grant, since
an older helper loses the mark silently. It is sent to every paired
server, older ones included, as a documented exception to capability negotiation: Go's HTTP server
ignores an unknown header, and the receiving server enforces the refusal either way.

## Editors, terminals and SSH reach a paired machine through this one

"Open in editor" or "Terminal" for a workspace on a paired machine runs on this machine's own
server, never on the paired one, which would open it on its own desktop. This server keeps a
managed OpenSSH alias per paired machine ([`MeshSsh`](../../apps/server/src/mesh/MeshSsh.ts))
whose ProxyCommand is `noli mesh ssh-proxy`, so the editor's SSH runs over the helper's `ssh_dial`
and never names an address. The host key comes from the helper's `ssh_info` and is never
re-pinned. A chat-only grant refuses SSH; that is not a lost pairing, so it never asks to pair
again, and the alias goes while the pin stays. The helper enforces SSH, but terminals, files and
previews reach the server as RPCs, so its session for a chat-only controller also leaves out
those scopes ([`meshControllerScopes`](../../apps/server/src/mesh/MeshSessions.ts)).

- **`~/.ssh/config` changes only with consent.** Editors run the system `ssh`, which reads only
  `~/.ssh/config`, so the aliases need one marked block at its top (`Host noli-*`, an Include of
  every home's `~/.ssh/noli/*/hosts.conf`, then `Host *`). It goes first because OpenSSH keeps the
  first value it reads, so a user's `Host *` lower down cannot reach an alias. The server adds it
  only after the user agrees (`ssh_config_consent`). Other tools want the first line too, so a
  block that is no longer first asks again and is never moved in the background, where Noli and
  that tool would keep undoing each other. Noli cuts only a block exactly as it wrote it, and
  leaves an edited one below the new one. A linked file is left alone, with the lines to paste. An
  editor that reads its own SSH config file (VS Code's `remote.SSH.configFile`) never sees the
  aliases.
- **One folder per Noli home.** Each home writes only `~/.ssh/noli/<hash of its state dir>/`, so
  a desktop app and a headless install under one user never drop each other's aliases. A
  cross-process lock on `~/.ssh/noli` serializes every write, and owner, links and hard links are
  checked before each atomic replace.
- **Alias names are stored, never recomputed.** The name is chosen when the key is first pinned
  and kept beside the pin, so renaming a machine never breaks an editor's recent hosts.
- **The ProxyCommand outlives the AppImage mount.** It runs the desktop's `noli` shim
  (`NOLI_CLI_PATH`) when there is one, and the server rewrites the aliases from the stored pins at
  start. SSH works only while this server runs anyway: the helper is its child.

## The Mesh helper on Windows

Mesh Core serves its local endpoints on named pipes there, and Noli follows its contract
([`meshEndpoint`](../../apps/server/src/mesh/meshEndpoint.ts)). An endpoint keeps its socket path,
but the file at that path holds a random key, and the pipe is named after the path and the key.

- **Whoever listens writes the key.** The helper does for `mesh.sock`; Noli does for the ingress and
  its `.context` sibling. A restart changes the key, so the file is read again for every connection.
- **The path is hashed as it is spelled.** Two spellings of one folder name two different pipes.
- **The helper checks the folders it is given.** A folder Node creates inherits its parent's access,
  which the helper refuses, so [`makeOwnerOnly`](../../apps/server/src/ownerOnlyDirectory.ts) closes
  it to other accounts first. The same call protects secrets, since Windows ignores mode bits.
- **The helper refuses administrator rights.** An elevated process's files and pipes belong to
  Administrators, not the user. Noli does not start it again, and Settings says why Mesh is off.
- **SSH needs Mesh Core 0.2.1 on the Windows side.** Its helper serves SSH itself, so Windows'
  OpenSSH Server is not involved. An older one answers `501`, which Noli reports as
  `ssh_unsupported`: that machine needs an update, not a new pairing. Reaching other machines from
  Windows works with either helper.
- **Aliases are written for Windows' own OpenSSH.** It starts the ProxyCommand itself, with no shell,
  so the line is double-quoted and runs the desktop's `noli.cmd` or `noli.exe` directly. Windows 10
  and Server 2022 ship OpenSSH 8.1, where an unknown option is an error and an Include that starts
  with a drive is a relative path: hence `IgnoreUnknown *` and paths from `~`. `~/.ssh/config` is
  staged in Noli's owner-only folder, because a file keeps the access it was created with and
  OpenSSH refuses one that others can write.
- **A remote path says what the paired machine runs.** One that starts with a drive is a Windows
  folder: editors get it as `/C:/…`, and its terminal is `cmd.exe`, not a login shell.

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
