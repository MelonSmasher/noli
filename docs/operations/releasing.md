# Releasing

[`.github/workflows/release.yml`](../../.github/workflows/release.yml) builds, checks, signs and publishes a release for every system Noli ships. Only the owner cuts a release. No workflow creates a tag, and only a stable `vX.Y.Z` tag push publishes one.

| System               | Desktop                       | Headless                     | Built on                                     | Checked by                                                  |
| -------------------- | ----------------------------- | ---------------------------- | -------------------------------------------- | ----------------------------------------------------------- |
| macOS, Apple silicon | dmg                           | `.tar.gz`                    | `macos-latest`, or the owner's Mac           | Update qualification, archive smoke run                     |
| macOS, Intel         | dmg                           | `.tar.gz`                    | `macos-26-intel`                             | The same                                                    |
| Linux, x86-64        | AppImage, Flatpak, `.deb`     | `.tar.gz`, `noli-server.deb` | `ubuntu-24.04`                               | The same, and each package installed; the `.deb` app opened |
| Linux, ARM           | AppImage, Flatpak, `.deb`     | `.tar.gz`, `noli-server.deb` | `ubuntu-24.04-arm`                           | The same                                                    |
| Windows, x86-64      | Installer (`x64-setup.exe`)   | `.zip`                       | `ubuntu-24.04`, cross-built as upstream does | Installed and opened on `windows-2025`, archive smoke run   |
| Windows, ARM         | Installer (`arm64-setup.exe`) | `.zip`                       | `ubuntu-24.04`, cross-built                  | The same on `windows-11-arm`                                |

Never drop a system because nobody here can test it (port plan, section 9). If one breaks, fix it in a follow-up release and say so in the notes. A job that fails for any system stops the release, so what is published is always the whole set.

The Windows files are not code-signed, since Noli has no Windows certificate: SmartScreen warns on first run, and the release notes should say so. With `AZURE_TRUSTED_SIGNING_*` set and `--signed` passed, the packager already signs them.

## One-time setup

Repository secrets (**Settings → Secrets and variables → Actions**). Noli's release already used the first three, so they carry over:

| Secret                       | Holds                                                                                                                                                                                                                                                                                                                                                           |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `APPLE_CERTIFICATE`          | The Developer ID Application certificate and key, as base64 of a `.p12`                                                                                                                                                                                                                                                                                         |
| `APPLE_CERTIFICATE_PASSWORD` | The `.p12` password                                                                                                                                                                                                                                                                                                                                             |
| `APPLE_SIGNING_IDENTITY`     | `Developer ID Application: <Name> (<TEAMID>)`; the team ID comes from it                                                                                                                                                                                                                                                                                        |
| `MACOS_PROVISIONING_PROFILE` | Optional and new: base64 of the Developer ID provisioning profile for the app ID `codes.noli`. It adds the in-app browser's passkeys: Touch ID passkeys when it grants the app's `webauthn` keychain group, and passkeys for web sites when it grants `com.apple.developer.web-browser.public-key-credential`, a restricted entitlement Apple grants on request |

Without the first three, the macOS build is unsigned; a tag release then fails. Without the profile, the app is signed with the base entitlements and the build log says in-app browser passkeys are off; the in-app browser then has no Touch ID passkeys and no passkey bridge. Builds are signed, not notarised, as Noli's were (port plan, section 8.5).

An environment **`release-signing`** (**Settings → Environments**) with yourself as required reviewer, deployments limited to tags `v*.*.*`, and two environment secrets. Noli's names are kept so its existing key moves unchanged:

| Secret                               | Holds                                                                                                 |
| ------------------------------------ | ----------------------------------------------------------------------------------------------------- |
| `TAURI_SIGNING_PRIVATE_KEY`          | The updater key in Tauri's format: base64 of the minisign secret-key file (key id `44A2B2BC677555B2`) |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Its password                                                                                          |

The updater key lives nowhere else in GitHub. Keep the offline backup.

An environment **`nightly-signing`** with no reviewer, deployments limited to the branch `qa`, and two environment secrets for the nightly key, which signs QA builds (see [QA builds](#qa-builds)):

| Secret                                 | Holds                                                                             |
| -------------------------------------- | --------------------------------------------------------------------------------- |
| `NIGHTLY_SIGNING_PRIVATE_KEY`          | The nightly key in the same format as the release key (key id `3A0C0877F8F04881`) |
| `NIGHTLY_SIGNING_PRIVATE_KEY_PASSWORD` | Its password                                                                      |

`node scripts/sign-update-payload.ts generate` makes a key in this format. Only nightly installs trust the nightly key, and only stable installs trust the release key, so neither can sign an update for the other.

## Cutting a release

1. On the commit to release, set the same `X.Y.Z` in `apps/server/package.json` and `apps/desktop/package.json`, and land it.
2. Push an annotated tag: `git tag -a vX.Y.Z -m "<release notes>" && git push origin vX.Y.Z`. The tag message becomes the release notes; the Version job refuses a lightweight tag or an empty message before anything builds. The first release built from this codebase must tell existing Noli users to install it fresh rather than take the in-app update (port plan, section 8.2).
3. The `model-data` job first fetches, once for every build, the newest publisher-signed model-data snapshot from `raw.githubusercontent.com` and verifies it against the pinned key (`scripts/benchmarks-prepare.ts`); without network access to it, the release fails. The workflow then builds the AppImage and desktop `.deb`, the dmg and `.app.tar.gz`, and the headless archives, each on its own CPU, and smoke-runs the archives. It qualifies the exact AppImages and the exact `.app.tar.gz` files: on each system an older build (the highest lower stable tag that carries this updater, else this source as `0.0.0`) updates itself to it on a loopback feed. The `linux-packages` jobs then repackage the AppImage and the Linux archive as the Flatpak and the headless `.deb` (see [Linux packages](#linux-packages)). The `windows` jobs wait for the Linux archive, which the Windows app carries for WSL; `windows-check` installs and opens the result, and runs the headless archive as a standard user to see Noli Mesh answer over its named pipe ([`scripts/smoke-windows-mesh.ps1`](../../scripts/smoke-windows-mesh.ps1)): the runner itself is elevated, which the Mesh helper refuses. [`scripts/smoke-windows-service.ps1`](../../scripts/smoke-windows-service.ps1) installs, restarts and removes the background service. On x86-64, which has a Docker engine, [`scripts/smoke-windows-docker.ts`](../../scripts/smoke-windows-docker.ts) drives real containers through an agent's guarded connection.
4. Approve the `release-signing` deployment. The job signs the AppImages, the macOS updater archives and the macOS and Linux headless archives, writes `noli-updater.json` (verified against the pinned production key) and `SHA256SUMS`. Everything else (the dmgs, the Flatpaks, the `.deb`s and the Windows files) is not an updater payload: `SHA256SUMS` covers it, and it gets no minisign signature. A Windows install shows the new version and links to the release.
5. The publish job creates a draft, downloads its assets again, checks `SHA256SUMS`, verifies the manifest, matches each AppImage's and `.app.tar.gz`'s digest to its passing qualification report, then publishes. It is marked latest only if it is newer than the current latest release.

A failed run leaves at most a draft. Delete the draft before running it again.

## Linux packages

All are standalone downloads, for x86-64 and ARM: there is no Flathub listing, Flatpak remote or apt repository, so users install each release's file by hand.

- **`Noli_<v>_<x86_64|aarch64>.flatpak`**, app id `codes.noli.Noli`. [`scripts/package-flatpak.ts`](../../scripts/package-flatpak.ts) unpacks the qualified AppImage into `/app/noli` and the headless archive into `/app/lib/noli`, adds the files of `org.electronjs.Electron2.BaseApp` (zypak, which Chromium's sandbox needs inside Flatpak) and the files in [`packaging/flatpak`](../../packaging/flatpak), and runs `flatpak build-finish`, `build-export --disable-sandbox` and `build-bundle` with no flatpak-builder and no privileges. The runtime is `org.freedesktop.Platform` 25.08; move it and the BaseApp branch together. The app runs its server on the host with `flatpak-spawn --host` ([`FlatpakHost.ts`](../../apps/desktop/src/flatpak/FlatpakHost.ts)), so the bundle grants host access and its metainfo says it is not a sandbox; Flathub would not accept it as it is.
- **`Noli_<v>_<amd64|arm64>.deb`**, package `noli`, the desktop app, packed by electron-builder from the same build as the AppImage. Its scripts in [`packaging/deb`](../../packaging/deb) are electron-builder's without the `/usr/bin/noli` link, which belongs to `noli-server`. Both packages can be installed together.
- **`noli-server_<v>_<amd64|arm64>.deb`**, the headless server only. [`scripts/package-deb.ts`](../../scripts/package-deb.ts) unpacks the archive to `/usr/lib/noli` without `install.sh`, links `/usr/bin/noli`, and takes `Depends` from `dpkg-shlibdeps` plus `git` and `ca-certificates`. It has no maintainer scripts and enables no service; `noli service install` writes a unit that runs `/usr/bin/noli`, and `noli update` refuses and points at apt.

The job installs the Flatpak and the headless `.deb`: the Flatpak into the runner's user installation (`flatpak run --command=/app/lib/noli/noli codes.noli.Noli --version`, `appstreamcli validate`, `desktop-file-validate`), the `.deb` with apt (`noli --version`, the `noli update --check` refusal, and `systemd-analyze verify` on the unit `noli service install` writes). It does not start the desktop app; the `linux` job does, from the desktop `.deb`.

To build them locally, install `flatpak` and `dpkg-dev`, add Flathub to a Flatpak installation, install `org.freedesktop.Platform//25.08` and `org.electronjs.Electron2.BaseApp//25.08` into it, then run both scripts on a machine of the target's CPU against a built AppImage and archive (without flags they print the ones they need). `FLATPAK_USER_DIR` points every `flatpak --user` command at a scratch installation. Zypak starts Chromium's sandboxed processes through the Flatpak portal, which only sees the real installations: in a scratch one, start the Electron binary directly with `flatpak run --command=/app/noli/noli codes.noli.Noli --no-sandbox`.

## Dry run

Push any commit to `release-dry-run`, for example `git push origin HEAD:release-dry-run`. The whole pipeline runs at the package version with a throwaway minisign key generated in the job, outside `release-signing`. The release files (`release-assets-dry-run`), the throwaway public key and the qualification reports are left as workflow artifacts. No release step runs. The macOS build is signed when the Apple secrets exist.

## QA builds

To get something to test by hand, move `qa` to any commit, for example `git push -f origin origin/staging:qa`. Nothing merges into `qa`; it only points at the commit to build. [`.github/workflows/qa.yml`](../../.github/workflows/qa.yml) builds the Linux x64 AppImage, the Linux x64 headless archive and the signed macOS arm64 dmg and updater archive in parallel and publishes them as a prerelease tagged `qa-X.Y.Z-nightly.YYYYMMDD.N`, keeping the newest ten. Once the workflow is on `main`, **Run workflow** in Actions builds any branch without moving `qa`.

QA builds stay on those two systems because they are the machines the owner runs them on; the limit does not apply to releases. A QA build skips the test suites, the update qualification, the macOS headless archive and the Linux packages, so it takes minutes rather than the full release. The nightly version brands it "Noli (Nightly)" and sorts it below `X.Y.Z`. It still shares the stable app's data directory, so a migration it runs is one-way.

A build of `qa` is also an update for nightly installs. Its `sign` job, in the `nightly-signing` environment, signs the AppImage, the macOS updater archive and the Linux headless archive with the nightly key and publishes `noli-updater.json` with them. A running QA build reads the release list and is offered the highest-versioned signed `qa-` prerelease; stable releases are not offered to it. Stable installs read only `/releases/latest`, which excludes prereleases, and trust only the release key, and the CLI resolvers read only `v` tags, so a QA build reaches none of them. A manual run from another branch is published without updater files and is never offered. A QA build installed before this updater existed runs the old one, which only looks for stable releases: install the first signed QA build by hand.

## Rotating the updater key

Every installed build pins the public key (`PRODUCTION_PUBLIC_KEY` in [`packages/shared/src/updateManifest.ts`](../../packages/shared/src/updateManifest.ts)), so a new key cannot be delivered by an update signed with it. To rotate:

1. Generate a new password-protected key in Tauri's format, for example with `tauri signer generate`, and back it up offline.
2. Release once more with the old key, with the new public key pinned in that build.
3. Replace both `release-signing` secrets. Releases after that are signed with the new key.

The nightly key rotates the same way, with `NIGHTLY_PUBLIC_KEY`, a QA build signed with the old key and the `nightly-signing` secrets. That one build pins the new key but is signed with the old one, so its `sign` job must pass the old public key to both `update-manifest.ts` commands with `--public-key`. Losing the nightly key only costs installing one QA build by hand.

If the old key is lost or compromised, step 2 is impossible: pin the new key, release, and every install must be upgraded by hand once. Say so in that release's notes.

## Running the macOS jobs on your own Mac

The macOS jobs (checks' package checks, the QA signed build, the release's Apple silicon build and promotion's macOS leg) run on hosted `macos-latest` / `macos-15` unless the `MACOS_RUNNER` repository variable is set to a JSON `runs-on`, such as `["self-hosted","macOS","ARM64","noli-mac"]`, and the run is the owner's: pushed, merged, tagged or opened by the repository owner from this repository. Forks, bots and anyone else always run hosted, so their code never reaches the Mac.

- Register the Mac as a repository runner with the label `noli-mac` (Settings → Actions → Runners, or `gh api -X POST repos/MelonSmasher/noli/actions/runners/registration-token`), then `gh variable set MACOS_RUNNER --body '["self-hosted","macOS","ARM64","noli-mac"]'`. `gh variable delete MACOS_RUNNER` goes back to hosted. Run it as a service (`./svc.sh install && ./svc.sh start`) so it survives reboots.
- The Mac needs Xcode (or its command line tools) and `rustup`; the jobs install Node, pnpm and the Rust target themselves. Give the runner its own tool cache: `AGENT_TOOLSDIRECTORY` and `RUNNER_TOOL_CACHE` in its `.env`, pointing inside the runner directory.
- One runner takes one job at a time, so macOS jobs queue behind each other.
- The signed builds import the Developer ID certificate into a temporary keychain under the job's temp directory, add it to the user's keychain search list and delete it when the job ends. A job killed mid-build can leave that entry in the list: `security list-keychains -d user` shows it, and `security list-keychains -d user -s login.keychain-db` resets it.
