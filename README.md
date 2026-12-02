# Noli

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/noli-wordmark-evergruv-dark.svg" />
  <img src="assets/brand/noli-wordmark-evergruv-light.svg" alt="Noli" height="64" />
</picture>

A desktop control surface for coding agents, built around [Oh My Pi](https://github.com/can1357/oh-my-pi) (OMP).

Noli runs agent threads per project with live, structured activity: turns, tool calls, questions and approvals, subagents and terminals. Its built-in Gateway routes model requests across your provider accounts. Mesh connects your own machines privately, so a desktop app can drive agents on any of them. Forge support for GitHub and GitLab covers issues, reviews, CI and releases.

**Status:** 0.1.0, the first public release. Expect rough edges.

## Components

| Component | Description |
| --- | --- |
| Desktop app | Tauri 2 shell and Svelte 5 interface. It bundles its own local server; no separate install is needed. |
| Headless server | `noli-server`, for machines you reach from the desktop app over Mesh. |
| Gateway | Model routing, provider accounts, usage accounting and quotas, inside the server. |
| [omp-noli](https://github.com/MelonSmasher/omp-noli) | OMP extension (bridge) that connects each OMP session to Noli. Installed and updated by Noli on request. |
| [noli-mesh-core](https://github.com/MelonSmasher/noli-mesh-core) | Pairing and authenticated peer connections over an app-owned Tailscale node. Pinned in `mesh-core.lock.json`. |
| npm packages | [`@melonsmasher/noli-contracts`](https://www.npmjs.com/package/@melonsmasher/noli-contracts) (protocol types) and [`@melonsmasher/noli-presentation`](https://www.npmjs.com/package/@melonsmasher/noli-presentation) (shared presentation logic). |

## Install

Download a build from [Releases](https://github.com/MelonSmasher/noli/releases):

| Platform | Desktop app | How the desktop app updates | Headless server |
| --- | --- | --- | --- |
| macOS, Apple silicon (13.0+) | `.dmg` | Download the new `.dmg` from Releases | `noli-server-<version>-macos-aarch64.tar.gz` |
| macOS, Intel (12.0+) | `.dmg` | Download the new `.dmg` from Releases | `noli-server-<version>-macos-x86_64.tar.gz` |
| Linux x86-64 (glibc 2.35+) | `.AppImage`, `.flatpak` | AppImage: **Update and relaunch** if user-writable; Flatpak: update through Flatpak | `noli-server-<version>-linux-x86_64.tar.gz`, `.deb` |
| Linux arm64 (glibc 2.35+) | `.AppImage` | **Update and relaunch** if user-writable | `noli-server-<version>-linux-aarch64.tar.gz` |
| Windows x86-64 | `Noli_<version>_x64-setup.exe` (NSIS installer) | Download and run the new installer from Releases | `noli-server-<version>-windows-x86_64.tar.gz` |

`SHA256SUMS` lists the digest of every release file. macOS builds are signed but not yet notarized, so the first launch may need **Open Anyway** in System Settings.
Windows builds are unsigned (SmartScreen: **More info → Run anyway**) and require WebView2, included in Windows 10/11.

Install the first updater-capable release manually. Noli does not self-update development builds or separately installed servers. See [Desktop updates](docs/desktop-updates.md) for package requirements and recovery.

On first setup, Noli installs its own copy of the official OMP release, its SDK and the `omp-noli` bridge when you approve it from the app. No separate OMP, Node or Bun installation is needed.

That copy keeps its own settings and credentials. It does not read a system OMP's `~/.omp` directory or its `agent/.env`. Enter service credentials on each machine from its local Noli connection: the Hindsight API token under **Settings → Agent runtime → Memory**, and Firecrawl's key under **Tools & services**. These service credentials are not synchronized over Mesh.

### Headless server

```sh
tar -xzf noli-server-<version>-<os>-<arch>.tar.gz
./noli-server serve        # foreground, for a service manager
./noli-server start        # background; also: status, stop
```

State lives in `~/.noli/server` (`%LOCALAPPDATA%\Noli\server` on Windows); set `NOLI_SERVER_DIR` to change it. The server log, `logs/server.log` there, rotates at 16 MiB. On Windows the server refuses to run elevated: start it from a normal user session.

On Linux, `./install-user.sh` from the archive installs the server for the current user under `~/.local` and enables a systemd user service, without sudo. For a system-wide install use `sudo apt install ./noli-server_<version>_amd64.deb`, then run `/usr/lib/noli-server/setup-user-service.sh --system` as each user that should run a server.

To control it from the desktop app, pair from **Settings → Noli Mesh** there, compare the emoji `./noli-server mesh status` prints, and approve with `./noli-server mesh approve <request>`. Approval grants control only. Add `--fleet-sync` to also sync fleet settings, provider accounts and forge accounts with that desktop, or allow it later with `./noli-server mesh replica <controller> --allow`.

## Build from source

Requirements:

- Rust 1.98, selected automatically by `rust-toolchain.toml`.
- Bun 1.4 or newer.
- The [Tauri 2 prerequisites](https://tauri.app/start/prerequisites/) for your platform.
- CMake, a C/C++ compiler, libclang and Go 1.24 or newer, for the bundled BoringSSL, libopus and speech engine. On macOS, the Xcode Command Line Tools; on Debian and Ubuntu, `cmake build-essential libclang-dev libasound2-dev`. On Windows, also NASM.

```sh
cargo test --workspace                # Rust tests
cd app && bun install
bun run tauri dev                     # desktop app with a debug server
bun run check                         # type and convention checks
```

Packages, from `app/`:

```sh
bun run tauri build                   # desktop app, including its server
bun run server:package                # headless server archive, in dist/headless/
bun run server:package:deb            # Linux: archive plus Debian package
```

Builds target the host platform; cross-compilation is not supported. The pinned Mesh Core helper is downloaded and verified automatically.

## Repository layout

| Path | Contents |
| --- | --- |
| `crates/noli-protocol` | Agent protocol every adapter implements. |
| `crates/noli-ui-api` | RPC commands and streams between clients and the server. |
| `crates/noli-wire` | Client/server framing, sessions, streams and feature negotiation. |
| `crates/noli-core` | Journal, migrations, command queues and crash recovery. |
| `crates/noli-server` | The server: projects, settings, OMP processes, local and Mesh clients. |
| `crates/noli-gateway` | Model routing, provider adapters, accounting and fleet replication. |
| `crates/noli-client` | Transport-neutral client core used by the desktop and mobile clients. |
| `crates/noli-client-mobile` | Mobile client library with generated Swift and Kotlin bindings. |
| `crates/noli-forge` | GitHub and GitLab APIs. |
| `crates/noli-adapter-*` | Agent adapters: OMP, a child-process transport, and a scriptable fake. |
| `app/` | Desktop app (Tauri shell and Svelte frontend) and packaging scripts. |
| `packages/` | The two published TypeScript packages. |
| `protocol/` | Generated JSON Schemas for the public contracts; tests fail when they are stale. |
| `docs/` | Design and reference documentation. |

## Contributing

Read [PERFORMANCE.md](PERFORMANCE.md) before changing server, client, Gateway, Mesh or UI code: its rules are mandatory. [AGENTS.md](AGENTS.md) holds the rules for coding agents working in this repository.

Target feature pull requests at `staging`. They do not run automatic CI, so run the relevant tests locally before merging. When a batch is ready, open one `staging` → `main` pull request (or mark a draft ready) and hold further staging merges until it lands. The promotion runs CI on the combined changes; merge it with a merge commit, not squash or rebase, to preserve staging history.

### Qualify a desktop release

Stable tag CI tests **Update and relaunch** on both Linux AppImage architectures with an isolated test key and release feed. It builds the baseline from the previous stable tag if that tag supports updater qualification, or from the candidate source at version `0.0.0` otherwise. Review the results before approving the protected signing job. CI compares the qualified payload digests with the downloaded draft assets before publishing. After publication, check live GitHub discovery separately from a production build. See [release qualification](docs/desktop-updates.md#release-qualification).

## Documentation

- [Desktop updates, release signing and recovery](docs/desktop-updates.md)
- [Forge reviews](docs/forge-reviews.md), [releases](docs/releases.md) and [CI variables](docs/forge-variables.md)
- [Forge CLI parity](docs/forge-cli-parity.md)
- [Bundled skills](docs/skills.md)
- [Task snapshots](docs/tasks/snapshots.md)
- [Gateway inventory](docs/gateway/inventory.md) and [OMP surface](docs/gateway/omp-surface.md)
- [Query plans](docs/query-plans.md)

## License

MIT. See [LICENSE](LICENSE).

The radio engine is adapted from Hermes Desktop under the MIT license; its attribution and license are kept in `packages/presentation/src/radio/LICENSE`. The inbox-and-timeline layout is inspired by T3 Code.
