# Desktop updates

A paired machine can also install this app's update, from its own sidebar: see [Headless servers](./headless.md#can-i-update-it-from-another-machine).

## Which builds update themselves?

| Installation                                                                     | How to update                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| -------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Official Linux AppImage                                                          | Choose **Update and relaunch** in **Software updates**. Run the outer AppImage file itself. The AppImage and its containing directory must both be writable by your user, and the directory must not be a sticky folder (such as `/tmp`) owned by someone else. Otherwise, use the release link and replace the file manually.                                                                                                                                                                                                                 |
| macOS                                                                            | Choose **Update and relaunch** in **Software updates**. Run `Noli.app` from your Applications folder or any folder on a writable volume, not from the mounted disk image or from a quarantined download that macOS runs from a temporary copy. Your user must be able to write both `Noli.app` and its folder. If it can't, for example when an administrator installed Noli in `/Applications`, Noli refuses to install: move Noli to a folder you can write, or install the release yourself. Noli never asks for an administrator password. |
| Linux Flatpak                                                                    | Download the newer Flatpak for your CPU (`Noli_<version>_x86_64.flatpak` or `_aarch64.flatpak`) from the release and run `flatpak install --user <file>`. The bundle comes from no Flatpak remote, so neither Flatpak nor Noli updates it for you.                                                                                                                                                                                                                                                                                             |
| Linux desktop `.deb`                                                             | Noli shows the new version. Download `Noli_<version>_amd64.deb` or `_arm64.deb` from the release and run `sudo apt install ./<file>`.                                                                                                                                                                                                                                                                                                                                                                                                          |
| Windows                                                                          | Noli shows the new version. Download `Noli_<version>_x64-setup.exe` or `_arm64-setup.exe` from the release and run it; it replaces the installed version and keeps your data. The installer is not code-signed, so Windows may warn before it runs.                                                                                                                                                                                                                                                                                            |
| A machine whose managed policy turns updates off, or whose policy cannot be read | Noli does not check for updates. Your administrator provides new versions.                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Linux packages from other sources, development and source builds                 | Link only. Use the package manager, install a release manually, or rebuild from source.                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Headless and remote servers                                                      | Not covered by desktop self-updates. Run `noli update` on the server, or update it from a paired machine: see [Headless servers](./headless.md). A server installed from the `noli-server` `.deb` updates only with apt: install the newer `.deb`, then run `noli service restart`.                                                                                                                                                                                                                                                            |

Releases are built for macOS (Apple silicon and Intel), Linux (x86-64 and ARM) and Windows (x86-64 and ARM). Support is best effort, since not every system is tested by hand before a release.

The Flatpak is not a sandbox. It runs its server, agents, terminals and editors on the host as your user, and shares your Noli home and Mesh identity with an AppImage on the same machine, so run only one of them at a time.

Install the first updater-capable release manually from [Noli Releases](https://github.com/MelonSmasher/noli/releases). A build without the updater cannot discover or install it for you.

## What happens during an update?

The desktop app checks [the latest stable GitHub release](https://api.github.com/repos/MelonSmasher/noli/releases/latest) 3 seconds after it starts, then every six hours, or when you check explicitly. After a failed check it waits 15 minutes, doubling each time up to six hours, and never less than GitHub asks for when it rate-limits the check. Checks are anonymous: no account, no proxy, no referer, only a `Noli/<version>` user agent. Redirects are followed at most three times and only to GitHub's own release hosts. Noli then reads `noli-updater.json` from that exact release tag. Drafts, prereleases and versions that are not newer than the running build are not offered. A release without the updater file, or without a package for this system, is offered as a link.

A nightly (QA) build checks [the release list](https://api.github.com/repos/MelonSmasher/noli/releases) instead and is offered only the newest QA build signed with the nightly key, never a stable release. Stable builds never see QA builds.

To stop the scheduled checks, turn off **Check automatically** in **Software updates**; Noli then makes no update request until you choose **Check for updates**, and a managed policy that turns updates off overrides the switch.

Checks read only bounded metadata. Noli never downloads a package until you choose **Update and relaunch**. It then checks, before anything on disk is replaced:

- that the offer has not changed since you clicked;
- the package's release tag, file name, size and SHA-256 against the release;
- the pinned updater signature, including the file name and version it was signed for;
- the package type and architecture;
- on macOS, after unpacking the bundle beside the installed one: that it contains only paths inside one `.app`, that `codesign --verify --deep --strict` accepts it, and that it is signed by the same team as the running app.

Noli then asks the window to save unsent drafts and waits up to 10 seconds; if they can't be saved it stays open and installs nothing. It stops the servers it started for itself (its bundled local server), checks that the running app is still the file it started from, and records the attempt with a backup of the current app. On Linux it renames the new AppImage over the old one. On macOS it moves the current `Noli.app` aside, moves the new bundle into its place and then deletes the old one. Noli quits, and the new build starts once the old process has exited: an AppImage without the old AppImage runtime's environment or open files, a bundle with `open -n`.

The new build reads the record of the attempt. It waits up to three minutes for its window to be ready and for its bundled server to report the new version. Then it deletes the backup and the record, and shows that the update finished. An update does not stop or replace a separately started server or any remote server. Machine connections, data and settings are kept.

Noli downloads an in-app update itself, so the new version carries no download quarantine. Gatekeeper checks what you download in a browser, which is why the first manual install can still prompt you. In-app updates rely on the pinned updater signature and, on macOS, on the bundle's code signature.

## Recovery

If Noli opens and shows a recovery notice, read it before retrying. Dismiss it only after checking the installed version and completing any restoration. Dismissing it keeps the backup. Noli never retries a possibly interrupted install by itself, and it refuses new installs until the notice is dismissed.

Each installed copy has an update journal, a private folder readable only by your user:

- **AppImage:** a hidden folder beside the real AppImage file (not beside a launcher symlink, not in the data directory). For `/opt/apps/Noli.AppImage` it is `/opt/apps/.Noli.AppImage.noli-update/`.
- **macOS:** `~/Library/Application Support/noli-v2/desktop-updates/<install key>/`, one folder per installed copy of `Noli.app`.

Its `attempt.json` records the attempt id, both versions, the install path, the backup path and the phase (`handoff`, `confirming`, `interrupted`, `relaunch_failed` or `health_failed`). The backup is `<attempt id>/previous.AppImage` or `<attempt id>/previous.app`, a copy of the whole bundle.

### Interrupted AppImage replacement

If the new build never started, stop Noli before touching the AppImage. Keep a copy of the failed AppImage, copy `previous.AppImage` back to the original install location with its executable permission (`chmod u+x` if needed), then launch that outer AppImage. Keep the backup until you know recovery worked. If the new build reached startup or you cannot tell, follow the data steps below before running the previous build.

### Interrupted macOS replacement

If the new build never started, quit Noli first. If `Noli.app` is missing from its folder, a hidden `.Noli.app.noli-new-old-<attempt id>` folder beside it may still hold the previous app; either way `previous.app` in the journal is a complete copy. Move any failed `Noli.app` aside and copy `previous.app` back to the install path as `Noli.app` with `ditto`, which keeps its signature. Then open it.

### Health check failed after relaunch

**Do not run the old build against data the new build may have changed.** The bundled server keeps its data in the Noli home: `~/.noli`, or the folder in `NOLI_HOME` when you set it. Its database is `userdata/statev2.sqlite` there, with its `-wal` and `-shm` files, next to `settings.json`, `attachments/` and `secrets/`. The server migrates that database in place when a new build starts.

Before it migrates an existing database, the server writes a copy beside it: `userdata/statev2.sqlite.pre-migration-v<number>`, where the number is the last migration the previous build had applied. The copy holds the data exactly as the previous build left it. Only the newest copy is kept; each migrating update replaces the one before. An update that is interrupted halfway keeps this copy and finishes on the next start; until it has, restore the copy before you open the previous build. If the server cannot write the copy, for example because the disk is full, it does not migrate and does not start. An update that changes no database schema writes no copy, and the previous build can use the database as it is.

1. Quit Noli and make sure its bundled server has stopped. Keep it stopped throughout recovery.
2. Copy the whole Noli home folder aside. Keep that copy whatever you do next.
3. In `userdata/`, move `statev2.sqlite`, `statev2.sqlite-wal` and `statev2.sqlite-shm` out of the folder.
4. Copy the newest `statev2.sqlite.pre-migration-v<number>` to `statev2.sqlite` in the same folder. Copy it, don't move it, so the backup stays until you know recovery worked. Anything done in the new build after it started is not in the copy.
5. Restore the previous app as above.

If there is no `pre-migration` copy and the update changed the schema, the previous build wrote no backup. Restore a copy of the Noli home you made before updating, if you have one. Otherwise, keep using the new version and ask for help rather than running the previous build against the migrated database.

### No app opens

Do not delete the Noli home or the update journal. Stop any remaining Noli processes for this installation. In the journal, `attempt.json` records the install path, the previous version and the backup location. If there is no usable backup, download the matching prior package from [Noli Releases](https://github.com/MelonSmasher/noli/releases). Follow the data steps above if the new build may have started, then the replacement steps. If you cannot identify the last working package, keep the copied data and ask for help before trying another version.
