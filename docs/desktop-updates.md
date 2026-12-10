# Desktop updates

## Which builds update themselves?

| Installation | How to update |
| --- | --- |
| Official Linux AppImage, x86-64 or arm64 (glibc 2.35+) | Choose **Update and relaunch** in **Software updates**. Both the AppImage and its containing directory must be writable by your user. Otherwise, use the release link and replace the file manually. |
| Linux Flatpak | Update through Flatpak, not Noli. For a standalone bundle without an update remote, download and install the newer `.flatpak` through Flatpak. |
| macOS, Apple silicon (13.0+) or Intel (12.0+) | Choose **Update and relaunch** in **Software updates**. Run Noli from your Applications folder (or any folder on a writable volume), not from the mounted disk image or a quarantined download. If your user can't write `Noli.app` or its folder, for example when an administrator installed it in `/Applications`, macOS asks for an administrator password before replacing it. |
| Windows x86-64, installed for your user by the NSIS installer | Choose **Update and relaunch** in **Software updates**. Noli runs the new installer in place, without elevation, and the installer reopens Noli. An installation outside your user profile, such as under Program Files, is link-only: run the new installer yourself. |
| Development and source builds | Link only. Rebuild from source or install a release manually. |
| Headless and remote servers, mobile clients | Not covered by desktop self-updates. Keep updating them separately. |

Install the first updater-capable release manually from [Noli Releases](https://github.com/MelonSmasher/noli/releases). A build without the updater cannot discover or install it for you. This is a one-time manual upgrade: macOS and Windows builds from before in-app updates on those platforms offer only the release link.

## What happens during an update?

The desktop process checks [the latest stable GitHub release](https://api.github.com/repos/MelonSmasher/noli/releases/latest) anonymously at startup and every six hours, or when you check explicitly. It reads `noli-updater.json` from that exact release tag, not from another project's forge or your signed-in account. Drafts, prereleases and versions that would not upgrade the running build are not offered. Releases without a matching updater asset are link-only.

Checks fetch only bounded metadata. Noli never downloads an installer until you choose **Update and relaunch**. Before closing the current app, it checks that the download matches the offer: the asset name and release tag, file size and SHA-256, the pinned updater signature (including the signed file name and version), and the package type and architecture. `SHA256SUMS` detects transfer errors; it is not a substitute for a signature or for operating system signing.

Noli saves drafts and waits for its own bundled server to stop safely before replacing itself. On Linux it replaces the AppImage file and reopens it. On macOS it replaces the whole `Noli.app` bundle in one atomic swap where the volume supports it, then reopens the same path. On Windows it stops its services, starts the new installer in update mode and exits; the installer reopens Noli when it finishes. The new app waits for its window to be ready and checks the bundled server's version. An update does not stop or replace a separately started local server or any remote server. Machine connections, data and settings are kept.

Noli downloads an in-app update itself, so the new version carries no download quarantine or Mark of the Web. Gatekeeper and SmartScreen check what you download in a browser, which is why the first manual install can still prompt you. In-app updates rely on the pinned updater signature described above and, on macOS, on the bundle's Developer ID signature.

## Signing setup for maintainers

- Generate a new password-protected updater key only for initial setup or rotation. From `app/`, run `bun run tauri signer generate --write-keys /path/to/offline/noli-updater.key` and enter a strong password when prompted. This is separate from macOS code signing and Windows installer signing.
- The current production updater public key has ID `44A2B2BC677555B2`. Only the public key belongs in source control; the verifier and desktop app must pin the same key.
- In GitHub, protect the `release-signing` environment with required reviewers and restrict it to trusted release tags. Put the private key contents in `TAURI_SIGNING_PRIVATE_KEY` and the password in `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` as environment secrets. Do not share the key with PR CI or package builds. Keep a secure offline backup of the encrypted private key and separately escrow its password.
- If the key or password is lost and the backup cannot be recovered, or if the signing key must be rotated, generate a new pair, change the pinned public key in the desktop app and the release verifier, and replace the environment secrets. Publish the new package as a **manual upgrade** and say so in the release notes: older builds pin the old key and cannot verify an update signed by the new one. If compromise is suspected, stop signing with the old key immediately and review any releases it signed.

## Release qualification

1. On the stable tag, CI builds and smoke-tests the release artifacts first. For every update target (both Linux AppImages, both macOS app bundles and the Windows NSIS installer) it keeps the final production payload untouched and builds a baseline package with the `qualification` feature on the same runner. The baseline uses the highest lower stable `vX.Y.Z` tag, at its original version, if that tag already supports self-install for that platform. If there is no such prior stable tag, or it lacks that support, CI falls back to the candidate source at version `0.0.0`. The job logs which baseline it chose. CI runs [`app/scripts/qualify-desktop-update.ts`](../app/scripts/qualify-desktop-update.ts) under Xvfb on Linux and [`app/scripts/qualify-native-desktop-update.ts`](../app/scripts/qualify-native-desktop-update.ts) on macOS and Windows, each with a local feed and a throwaway signing key. macOS qualification installs the baseline bundle into a user-owned Applications folder and drives it with real input through System Events. Windows qualification installs the baseline per user and drives WebView2 over its debugging port as a disposable standard user. The feed signs the **exact** production payload bytes; do not rebuild, repackage or modify the candidate after its final build and any OS signing or notarization.
2. To repeat a package test on a supported machine, use an older packaged qualification build and the final production payload. From `app/`, run:
   ```sh
   bun scripts/qualify-desktop-update.ts --old /path/to/older-qualification.AppImage \
     --new /path/to/Noli_1.2.3_amd64.AppImage --version 1.2.3 \
     --target linux-x86_64-appimage --report /path/to/qualification.json
   ```
   For arm64 use `linux-aarch64-appimage` and the arm64 package. Install `xvfb`, `xauth`, `xdotool` and `xclip` and have the pinned Bun/Tauri CLI and Rust available. On macOS or Windows, run `bun scripts/qualify-native-desktop-update.ts` with the same options: `--old` is the qualification `Noli.app` or `Noli_<old>_x64-setup.exe`; `--new` is `Noli_1.2.3_aarch64.app.tar.gz`, `Noli_1.2.3_x86_64.app.tar.gz` or `Noli_1.2.3_x64-setup.exe`; `--target` is `darwin-aarch64-app`, `darwin-x86_64-app` or `windows-x86_64-nsis`. On macOS the terminal running it needs Accessibility and Automation access to System Events. On Windows the update runs as a disposable standard user. From the repository root, in an elevated PowerShell with `RUNNER_TEMP` set to a scratch folder, run `app/scripts/windows-mesh-smoke.ps1 -Action Create` first. It creates the account and its scratch root and writes `NOLI_SMOKE_USER`, `NOLI_SMOKE_ROOT` and `NOLI_SMOKE_CREDENTIAL` to the file named by `GITHUB_ENV`; export those values. Afterwards run `-Action Cleanup` to delete the account. Confirm only one desktop offer appears and no installer is requested until clicked. After **Update and relaunch**, confirm the draft comes back, machine connections still work, and the app and bundled server report the target version. Do not use production signing secrets for this test.
3. Review every passing qualification report (one per target) before approving `release-signing`. Stable CI signs the final artifacts and checks the target names and signatures against the pinned key. Before publication, it downloads the draft assets, verifies their bytes and updater manifest, and compares each payload's digest with the corresponding passing report. Prereleases have first-install packages but are not signed for the updater and do not advance latest-stable discovery.
4. Separately, after a stable release becomes latest, launch an older production build and check **Software updates** against the live GitHub feed. Confirm it sees the correct release and tag-scoped manifest without credentials or test overrides. This live discovery check does not replace the isolated package tests.

## Recovery

If Noli opens and shows a recovery notice, read it before retrying. Confirm recovery there only after checking the installed version and completing any restoration. Noli does not retry a possibly interrupted installer by itself.

### Interrupted AppImage replacement

If the new build never started, stop Noli before touching the AppImage. The recovery notice shows the previous AppImage's backup path. The update journal is a private, hidden directory beside the real AppImage file, not beside a launcher symlink or in the data directory. For `/opt/apps/Noli.AppImage`, it is `/opt/apps/.Noli.AppImage.noli-update/`. Keep a copy of the failed AppImage, copy the previous AppImage back to the original install location with its executable permission (`chmod u+x` if needed), then launch that outer AppImage. Keep the backup until you know recovery worked. If the new build reached startup or you cannot tell, check for migrations before running the previous build.

### Interrupted macOS or Windows replacement

On macOS and Windows the update journal lives in Noli's local app data, not beside the app: `~/Library/Application Support/codes.noli/desktop-updates/<install key>/` on macOS and `%LOCALAPPDATA%\codes.noli\desktop-updates\<install key>\` on Windows. There is one folder per installed copy. Its `attempt.json` records the install path, both versions and the backup path, which is `<attempt id>/previous.app` (a copy of the whole `Noli.app` bundle) on macOS and `<attempt id>\previous\` (a copy of the whole install folder) on Windows. If the new build never started, quit Noli first. On macOS, move the failed `Noli.app` aside and copy `previous.app` back to the install path as `Noli.app` with `ditto`, which keeps its signature. If you can't write the install folder (for example an administrator-owned `/Applications`), run both steps as an administrator: `sudo mv /Applications/Noli.app /Applications/Noli-failed.app` and `sudo ditto <backup>/previous.app /Applications/Noli.app`. On Windows, either run the previous version's installer from [Noli Releases](https://github.com/MelonSmasher/noli/releases) or copy the contents of `previous\` back over the install folder. Keep the backup until you know recovery worked. If the new build reached startup or you cannot tell, check for migrations before running the previous build.

### Health check failed after relaunch

**Do not run the old build against data the new build may have migrated.** The app-owned server's Core store is `noli.db` in the app data directory (or in `NOLI_DATA_DIR` when you set it); the Gateway store is `gateway/gateway.db` next to it. Each migration backs up that store next to its database as `<db>.pre-migration-v<N>`, where `N` is the schema version it migrated **from**. Core and Gateway have separate version numbers; use each store's matching backup from before this attempt, not simply the backup with the largest number.

1. Stop Noli and verify its app-owned local server is stopped. Keep it stopped throughout recovery so nothing can write to the stores.
2. Copy aside the failed-attempt data so it is available for diagnosis or recovery. Preserve the entire app data directory if possible, including both databases, any `-wal` and `-shm` files, and the migration backups.
3. For **each** affected store, move the failed database and any `-wal`/`-shm` files out of the active path. Copy its matching backup to the original database filename. Restore all affected stores before restarting anything. If you cannot determine whether both stores migrated or cannot find the matching backups, leave the failed data intact and seek help rather than guessing.
4. Restore the previous app as above, or obtain that exact version from [Noli Releases](https://github.com/MelonSmasher/noli/releases). Only now start the previous build and verify the data and connections.

### No app opens

Do not delete the data or the update journal: the hidden `.<AppImage filename>.noli-update/` directory next to the real AppImage, or the `desktop-updates` folder on macOS and Windows. Stop any remaining Noli processes for this installation. In the journal, `attempt.json` records the install path, previous version and backup location. If there is no usable backup, download the matching prior package and check it against that release's `SHA256SUMS`. Apply the store recovery steps first if the new build may have started, then follow the replacement steps above. If you cannot safely identify the last working package or matching backups, keep the copied data and ask for help before trying another version.
