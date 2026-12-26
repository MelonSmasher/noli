# Environment authentication

The environment issues its own sessions and enforces their capabilities. See
[SECURITY.md](../../SECURITY.md) for the overall threat model.

## Scoped sessions and delegation

- **Narrowing only.** Pairing delegates a set of scopes. Exchanging a bootstrap credential can
  narrow a grant, never widen it. Client labels and device metadata have no authorization role.
- **`access:write` hands out what the session holds and revokes anything.** Every route that
  returns a credential to the caller requires `access:write` and every scope that credential
  carries: a pairing link and an MCP sign-in approval. Revoking is not capped by the caller's
  scopes. The one exception is a peer link over Noli Mesh, approved by the linking machine's
  full-control Mesh grant ([peer links](./05_remote.md#peer-links)).
- **Why the default grant includes management scopes.** `terminal:operate` and
  `orchestration:operate` already grant OS-user execution (which can invoke `noli auth session issue`),
  so withholding access management from the default grant would not be a real boundary.
  Narrower clients receive explicit scopes.
- **No recoverable secrets in read models.** Only the creation response returns a raw pairing
  credential; access listings expose metadata only.
- **DPoP binding.** Browser cookies, bearer tokens, and DPoP tokens share the scoped session model.
  DPoP binds tokens to a client proof key; an invalid proof must fail rather than fall back to
  bearer auth. Plain paired DPoP sessions renew in place so live sockets and Sharing & access rows
  stay stable; CLI and desktop sessions never self-renew so revoking/unlinking cuts
  them off.
- **WebSocket tickets and per-RPC authorization.** Bearer and DPoP clients mint short-lived tickets
  over authenticated HTTP so long-lived tokens never appear in socket URLs. DPoP RPC tickets stay
  proof-key bound at upgrade. A successful handshake grants no extra authority: every RPC declares
  and checks its required scope in [`RpcAuthorization.ts`](../../apps/server/src/auth/RpcAuthorization.ts).
- **Secret references need `providers:manage`.** A request that names a secret for the server to
  read needs `providers:manage` on top of its method's scope, whether the reference is saved in
  settings or used once, as in a secret request answered with a reference. Typed values need only
  the method's scope. Clients hide the secret provider picker from sessions without it.
- **Project scripts need `orchestration:operate`.** The host runs a saved project script itself,
  on worktree creation and on settle, so saving one needs `orchestration:operate` on top of
  `settings:write`, whether it arrives in a settings patch or a project update. A scheduled
  task's gate script is the same kind of host command and rides on the task's
  `orchestration:operate` save; agents cannot set one because MCP `schedule_task` omits it.
- **Backward-compatible scope evolution.** Token exchange intersects requested scopes with the
  pairing grant, dropping retired/unknown names and failing before consuming a link if none remain.
  Stored grants are never expanded when scopes split. Auth responses preserve legacy `scopes`
  alongside exact `permissions` so older clients and servers stay compatible.

## Non-standard principals

- **MCP clients (`mcp-client`) are a separate audience.** Outside agents authenticate on `/mcp` via
  PKCE OAuth ([McpOAuth](../../apps/server/src/auth/McpOAuth.ts)), with stateless client
  registration so unauthenticated callers cannot grow server state. Users grant read-only access or
  a runtime-mode ceiling rather than raw scopes. Every non-`/mcp` HTTP and WebSocket route rejects
  `mcp-client` sessions (except the read-only thread relay restricted to
  [peer links](./05_remote.md#peer-links)). Every MCP tool must statically declare its access level in
  [`McpToolAccess.ts`](../../apps/server/src/mcp/McpToolAccess.ts), and thread-only tools must still
  refuse outside callers in handlers—hiding from tool listings is only discovery. A workflow run
  picks its own modes, so only a caller at the broadest mode a thread may run in here (full access,
  or an administrator's ceiling below it) can start or change runs, change what workflows store, or
  read webhook paths. Narrower callers can still read runs.
- **A project's worktree layout commands run only as a person approved them.** The commands come
  from the project folder's `noli.json` and run as the server's OS user, so each runs only after a
  client session holding `terminal:operate` approved its exact text for that project.
  [`TaskFolders`](../../apps/server/src/workspace/TaskFolders.ts) is the only place they run and
  checks the approval, managed policy, and who asked at every run. Recording an approval is a
  client RPC only: `noli/no-layout-command-approval-writes` keeps the write side out of every
  other module, MCP tools included. For an agent's own worktree request, a thread below Full access
  gets neither these commands nor the project's setup script, approved or not. The asking thread's
  modes are read when each is about to run, a thread recorded above the administrator's
  `maxRuntimeMode` is not in Full access, and neither is an asking thread that can no longer be
  read. A command that waited for another one's turn is checked again, who asked, file and
  approval, before it starts; one refused then ran nothing, so the project's `remove` does not run
  for it either.
- **A repository's push hooks run for an agent below Full access only as a person approved
  them.** `pull_request_create` pushes as the server's OS user, and Git would run the checkout's
  `pre-push` and `reference-transaction` hooks, which the agent may have written. By the rule
  above for who is in Full access, a thread below it gets every Git command of that call with
  hooks off (`GitVcsDriver.RepositoryHooks`), except the push itself once a person approved the
  hooks by a digest of their contents. Hooks are the files in the hooks directory and the ones
  Git's configuration defines (`hook.<name>.command` with `hook.<name>.event`, which Git 2.54 and
  later run, read from every configuration file Git reads and whatever those include). Off means
  `-c core.hooksPath=/dev/null` on the command line, which every supported Git honors, and
  `hook.<name>.enabled=false` for each configured hook. The driver reads the hooks again as its
  last step before starting that push. If they are not the approved ones, nothing is pushed and
  the person is asked about the hooks as they are now; if none is left to run, the push goes ahead
  with hooks off and no request. A hook file or a setting that cannot be read (anything but a
  missing file) fails the push: unknown never counts as no hook.
  The approved push gets a hooks directory of its own for as long as it runs, made under
  `push-hooks` in the server's state directory (outside every checkout, and not the system temp
  directory), holding one launcher per approved hook that starts the hook by its own path (so
  husky's `$0`-relative lookups still work); a file that appears among the repository's hooks
  during the push is not run, and every configured hook but the approved ones is disabled. Git
  skips a hook file it may not execute and pushes without it, so before Git starts the driver
  writes one more script there the same way and runs it. Unless that script ran and exited 0
  (the directory is on a `noexec` mount, the run was refused, or it did not end in time), nothing
  is pushed and the tool says the hooks could not be started. That is checked for the launchers
  only: a hook the launcher cannot start in turn fails the push in Git, as any failing hook does.
  Windows has no such permission and is not checked. The digest covers what it names and no more: each configured
  hook's name, command and the points of the push that start it, each hook file Git starts and, where that file is the shim husky 9
  and Vite+ install (`. "$(dirname "$0")/h"`), the runner `h` beside it and the script of the
  hook's name one directory up, such as `.husky/pre-push`. A named file edited after that last
  read and before Git starts it runs as edited, as does a configured hook added in that time.
  Only hooks are limited: other programs Git's configuration can name for a push, such as
  `core.sshCommand`, a credential helper or a remote helper, run as configured.
  The tool asks by MCP elicitation
  ([`McpClientInput`](../../apps/server/src/mcp/McpClientInput.ts)): a sessionless client is
  answered with the request and calls the tool again with the reply, so a handler that asks must
  be safe to run from the start twice. It reads that reply before any push
  (`McpClientInput.answered`): a decline pushes nothing, whatever the hooks are by then. A call
  asks at most three times; the request's state carries the count, so it holds across a
  sessionless client's calls. A client that cannot be asked gets the push with hooks off.
  The Claude and Codex adapters never answer a request Noli's own tool made, whatever the
  turn's runtime mode and whatever was allowed for the session: it always reaches the person.
  In those threads the approval is the person's answer in the app, not the client's reply. The
  request is kept with the thread's MCP session under an id of its own and the state it was
  asked for; the adapter, which receives the person's pending-request response, leaves the
  answer with the thread's requests that ask that message; and the tool pushes only when the
  request the reply names (by the id in its state) holds an approval for that state. That reads
  the request once and ends it. A reply of "accept" for a request the person did not approve,
  or one that is gone because the server restarted or the thread's session was replaced, pushes
  nothing: the tool fails saying Noli has no approval from the person, and the next call
  asks again. A decline or cancel in the reply pushes nothing whatever the app recorded.
  For a client Noli shows no request for (an outside MCP client that declared elicitation,
  or a provider whose adapter does not pass on the person's answer), the client's reply is all
  there is and is taken as the person's answer.
  What those files go on to run, such as a package script or a file they source, is not part of
  the digest, so an approval is for the named files and not for everything the push executes.

### Desktop frontend selection

The [native picker](../../apps/desktop/src/window/DesktopFrontendPicker.ts) authorizes code and future edits to run with the desktop bridge and the existing app origin. Keep this decision outside renderer IPC, synced settings, deep links and agent tools. The desktop preference pins a canonical build folder or a development server origin and worktree public key. A URL alone cannot establish which checkout now owns a port.

The [Vite plugin](../../apps/web/vite/desktopFrontend.ts) keeps its signing key outside the served tree. The [desktop proxy](../../apps/desktop/src/electron/FrontendServer.ts) verifies fresh proofs for the connection and assets before serving them on the desktop origin. Vite hot reload notifications use the normal WebSocket, so use a trusted network. After a disconnect, the desktop keeps the override and reconnects only to the same pinned key. Once it installs the new instance, new requests reject the old one; per-request challenges already stop replayed proofs. The renderer can check whether an override is active and restore the bundled frontend. Only the native picker can select a new source.

### Reusable dev credential

Web development servers can accept a fixed `NOLI_DEV_AUTH_TOKEN` across worktrees and ports on one
hostname (see the [development runbook](../operations/00_development.md#reusable-dev-credential)). It
grants administrative access and is ignored by desktop and non-development servers.

Each environment hashes the value into its own database record and keeps independent SQLite state,
signing keys, and revocation state. Normal credentials always take precedence: a rejected normal
credential never falls back to the reusable dev credential.

## Source control identity

A project pin or host default selects an identity for writes. Removing a profile deletes its credentials and leaves its assignments blocked until someone clears or replaces them. When settings cannot be decoded, even the list of paused hosts is unknown. Until settings recover, the server blocks provider CLI calls, including discovery, and suppresses inherited HTTPS credential helpers for all hosts in new Git operations. Running shell sessions keep their launch environment and need a restart.

Git selects a helper per HTTPS host, while a shell inherits one configuration directory per CLI. In a checkout using the machine login, the CLI shim refuses explicitly addressed secondary hosts with managed or paused accounts. Their Git helpers already select an isolated profile or block access. A helper must clear the machine-login guard before invoking the managed executable so the shim cannot redirect the request to the machine keyring.

A first sign-in can set a default only when no default exists. The default follows the account's sharing scope, so a fleet account can become active on peers. Keep the check and update in the same settings mutation to prevent a concurrent sign-in from replacing the choice.

Lookup and cloning for a new project have no checkout owner. Neither the server's startup directory nor the chosen parent directory should supply an existing project's credentials. Discovery for publishing must use the checkout owner and destination that creation will use. A new project has no checkout yet, so its confirmation starts with the machine defaults and creation verifies the newly allocated project against the checkout. Changes to ownership or credential revisions require another confirmation. Older clients omit the confirmation, so write-time checks still apply but the server cannot verify which identity the user saw earlier. Declare the destination of each adapter operation in [the routing table](../../apps/server/src/sourceControl/routeDriver.ts), including live streams and verification reads. [Account selection](../../apps/server/src/sourceControl/accountRouting.ts) preserves the project through to the credential lookup because a managed CLI command can name a different server from the checkout remote.

Forgejo and Gitea defaults are per HTTPS host and port. A different SSH name can be an alias for a managed server. When a host default exists and the SSH name has no match, pin the intended profile or explicitly choose the machine login in project Settings. When two Gitea instances share that authority under different URL paths, use a project pin for each instance. The CLI matches the repository path inside the selected profile.

Machine-local CLI profiles isolate the integration's home directory. Only the dedicated login terminal shares that home. Deletion first renames the directory to `.retiring`. The committed settings decide whether crash recovery restores or destroys that directory, so cleanup must never infer deletion from the rename alone.

## The environment is the filesystem boundary

Projects are organizational boundaries, not filesystem sandboxes. `filesystem:read` permits reading
any file the server's OS user can read (for example, artifacts an agent writes in a temp directory,
or a folder a worktree links in from outside it). Writes stay inside the workspace root, symlinks
included; see [`WorkspaceFileSystem.ts`](../../apps/server/src/workspace/WorkspaceFileSystem.ts).

Signed asset URLs are bearer credentials for a single canonical file, rechecked by device/inode
identity on serve ([`AssetAccess.ts`](../../apps/server/src/assets/AssetAccess.ts)). They never
grant access to sibling files, with one exception: the URL of an HTML page opened from a workspace
also serves the files that page loads (styles, scripts, images, media, fonts and other pages) from
the page's own folder and the folders below it. It serves no hidden file, and no file that a link
in that folder points to outside it. Because `filesystem:read` is checked only at mint time, an
issued URL remains valid until it expires even if the session or grant is revoked.

## Docker is attributed, not sandboxed

Each thread's agents and terminals get their own Docker socket, a proxy in the server
([`DockerProxy`](../../apps/server/src/docker/DockerProxy.ts)) that records what the thread makes
and checks what it asks for. It is attribution and guardrails, not a sandbox: the engine's socket
is root on the host, and an agent running as your user can open it directly.

- **Proxy plus watcher.** The proxy is the only place that knows which thread asked, because the
  daemon never learns a client's process; but anything can bypass it. So the engine's event stream
  ([`DockerInventory`](../../apps/server/src/docker/DockerInventory.ts)) is the source of truth for
  what exists, and the `docker_resources` rows the proxy writes are the record of who owns it.
  Labels are for people: no label alone decides ownership, removal or hiding, and a resource with
  no row is the user's.
- **Never Docker's prune endpoints.** They remove everything unused, the user's resources
  included. Prune, Clean up and the deletion rules remove item by item from Noli's own rows, each
  rechecked against Docker first; the proxy refuses agents' prune calls too.
- **Volume files go through a helper that never starts.** It is created from Noli's own empty
  image with the volume as its only mount, read-only, and no network, so Docker resolves every
  path inside that container's filesystem, which holds nothing but the volume; a symlink raced in
  by another container can reach no host file, other volume or image. It is refused on engines
  where that is unproven, every engine on Windows among them.

### Docker on Windows

The guard is the same proxy with the same rules. What differs is how it is reached, how it reaches
the engine, and what a path means. Where Noli can't tell what a request leads to, it refuses it
whatever the rules allow; `scripts/smoke-windows-docker.ts` checks all of it with `docker.exe`.

- **A thread's endpoint is a loopback port with a key, not a named pipe**
  ([`DockerThreadEndpoint`](../../apps/server/src/docker/DockerThreadEndpoint.ts)). Node makes only
  byte-mode pipes, on which Docker's clients can't end their input and go on reading, so
  `docker run -i` would hang; and it can't set a pipe's access list. The port speaks TLS and lets in
  only the client certificate made for that thread and bind. Its key is in a folder only the user
  can open; where that fails the thread gets an address nothing answers at, since with no
  `DOCKER_HOST` its clients would find the engine's pipe. The certificates are signed by a
  key that is thrown away, so no other certificate ever fits.
- **Calls that take the connection over go through `docker system dial-stdio`**
  ([`DockerDialStdio`](../../apps/server/src/docker/DockerDialStdio.ts)). An engine's pipe marks the
  end of one side's output with an empty message. libuv passes that to Node as a read of nothing,
  which Node drops, and ending a pipe's writing side in Node closes the whole pipe soon after. Don't
  call `end()` on, or write an empty buffer to, a socket connected to an engine's pipe.
- **A bind source is one kind of path or it is refused**
  ([`DockerWindowsPaths`](../../apps/server/src/docker/DockerWindowsPaths.ts)): a folder on a drive.
  Every named pipe is refused, because any may lead to the engine, and so is every path inside
  Docker Desktop's virtual machine, whose links Noli can't follow. Docker is given the resolved
  folder and not the spelling asked for: a drive letter can be remapped for one user alone, and the
  Windows daemon lower-cases a bind before it opens it, which in a case-sensitive folder is another
  folder.
- **Windows containers publish a port to every address or not at all**, so a port with no address is
  a question for the rules there, where elsewhere the proxy binds it to loopback.
