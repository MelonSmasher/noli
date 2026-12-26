# Headless servers

A headless server is Noli without the desktop app: the `noli` command, running as a service for your user on a machine you reach from your other machines over Noli Mesh.

## Which systems?

Every system the desktop app runs on. Download the file for the machine from [Noli Releases](https://github.com/MelonSmasher/noli/releases):

| System               | File                                 |
| -------------------- | ------------------------------------ |
| Linux, x86-64        | `noli-<version>-linux-x64.tar.gz`    |
| Linux, ARM           | `noli-<version>-linux-arm64.tar.gz`  |
| macOS, Apple silicon | `noli-<version>-darwin-arm64.tar.gz` |
| macOS, Intel         | `noli-<version>-darwin-x64.tar.gz`   |
| Windows, x86-64      | `noli-<version>-win32-x64.zip`       |
| Windows, ARM         | `noli-<version>-win32-arm64.zip`     |

## How do I install it?

On Linux and macOS, unpack the archive and run its installer as your normal user, without `sudo`:

```sh
tar -xzf noli-<version>-linux-x64.tar.gz
./noli-<version>-linux-x64/install.sh
```

`install.sh` runs `noli --version` first, so a build that does not run on the machine changes nothing. It then copies the folder to `~/.local/lib/noli/<version>/`, points `~/.local/lib/noli/current` at it, links `~/.local/bin/noli` to `current/noli` and installs the service. It refuses to replace a file or link it did not write. One previous version stays for rollback; older ones are removed. Set `NOLI_INSTALL_SKIP_SERVICE=1` to skip the service.

Put `~/.local/bin` on your `PATH` if it is not there already. Running `install.sh` from a newer archive installs that version the same way.

### On Windows

Unpack the zip anywhere your user can write and run `noli.exe serve` from a normal window, not one opened with **Run as administrator**: Noli Mesh refuses to start with administrator rights. To keep it running without a window, run `noli.exe service install`, as below. There is no `noli update` on Windows yet: to update, run `noli.exe service uninstall`, unpack the newer zip and run `noli.exe service install` from it. Windows may warn that the file is from an unknown publisher, because Noli's Windows files are not code-signed. Docker works with Docker Desktop and with Docker Engine for Windows containers; attaching, `docker exec` and builds need `docker.exe` on the machine, and browsing a volume's files is not available. SSH to this machine over Noli Mesh is not available yet.

### With the `.deb` on Debian or Ubuntu

Linux releases also include `noli-server_<version>_amd64.deb` (`_arm64.deb` for ARM), the same server packaged for apt. `SHA256SUMS` in the release lists its checksum.

```sh
sudo apt install ./noli-server_<version>_amd64.deb
noli service install
```

It installs Noli to `/usr/lib/noli` and the `noli` command to `/usr/bin`, and starts nothing by itself: run `noli service install` as your normal user, as below. To update, install the newer `.deb` with apt, then run `noli service restart`. `noli update` does not update a `.deb` install and says so.

## How do I keep it running?

`noli service install` runs `noli serve` as a service for your user, started at login and restarted if it stops. It writes one file, or on Windows one scheduled task, which it marks as its own, and refuses to touch one of the same name that you wrote:

- **Linux:** a systemd user unit, `~/.config/systemd/user/noli.service`. A user service stops when you log out unless lingering is on for your user; `noli service install` says so and prints the `loginctl enable-linger` command, which may need an administrator. Logs: `journalctl --user -u noli`.
- **macOS:** a launch agent, `~/Library/LaunchAgents/codes.noli.server.plist`. Logs: `~/Library/Logs/codes.noli.server.log`.
- **Windows:** a scheduled task named `Noli server` and your account's id, with no window. It starts when you sign in, stops when you sign out, and is started again within a minute if it stops. It runs the `noli.exe` you installed it with, so run `noli.exe service install` again if you move the folder. If it does not start, run `noli.exe serve` in a window to see why.

`noli service status` shows whether the service is installed, starts at login and runs. `noli service restart` restarts it. `noli service uninstall` stops it and removes the file or task, and leaves Noli and its data in place.

On Linux and macOS the service runs `~/.local/lib/noli/current/noli`, or `/usr/bin/noli` for a `.deb` install, so it keeps working across updates.

## How do I reach it from my other machines?

Over Noli Mesh, and only after you pair. With the service running:

1. On the server, run `noli mesh login`. It turns Noli Mesh on and, the first time, prints a Tailscale sign-in link to open in any browser.
2. On the machine you work from, open **Settings → Environments**, choose **Find machines** under **Noli Mesh**, then **Pair** next to the server.
3. On the server, run `noli mesh status`. It lists the pairing request with its id and emoji. Run `noli mesh approve <request id>` only if both machines show the same emoji in the same order. Add `--fleet-sync` to also let the two machines share settings, accounts, sign-ins and usage, or `--chat-only` to keep it to chats. A new sync pairing shares all four once the machines sync. Turn a category off with `noli mesh share <machine> --sign-ins off` (or `--settings`, `--accounts`, `--usage`). `noli mesh share <machine>` alone shows what is on here and what still waits for the other machine.
4. Confirm on the machine you work from. The server then appears under your connections. No code or sign-in is needed after that.

`noli mesh status` also lists the devices that may use this server. `noli mesh access <device id> --full`, `--fleet-sync` or `--chat-only` changes what one may do without pairing again; the new access applies at once. `noli mesh revoke <device id>` stops one and ends its session. `noli mesh disconnect` turns Noli Mesh off on the server.

A paired device can do anything on the server that the server's own user can, including updating it.

## How do I update it?

```sh
noli update --check   # only report whether a newer Noli is published
noli update           # update, after asking; --yes skips the question
```

`noli update` finds the latest stable release the same way the desktop app does, and reads the same signed `noli-updater.json`. A nightly (QA) install finds the newest signed QA build instead. It downloads the archive for this machine and checks its size, SHA-256 and updater signature before unpacking it. Then it runs the new `noli --version`, moves the new version to `~/.local/lib/noli/<version>/`, switches `current` to it in one step, restarts the service and waits up to 15 minutes for the server to report the new version, since its first start may migrate a large database. The previous version stays installed; older ones are removed.

It updates only an install made by `install.sh`. A `noli` run from anywhere else, or from a version folder that is not `current`, refuses and says why. Only one update runs at a time: while one runs, `~/.local/lib/noli/update.lock` holds its process id, and a second `noli update` stops with "An update is already running". A lock left by a process that has ended is replaced.

### When an update fails

A failure before `current` switches changes nothing. After the switch, Noli does not roll back by itself: the new version may already have migrated your database. It records the attempt in `~/.local/lib/noli/update-attempt.json`, with the phase it reached (`swapping`, `restarting`, `health_check`, then `health_failed` or `interrupted`), and refuses new updates until you decide. A new version that only needed longer than the wait settles this by itself: once it is up, the attempt is over and updates run again. Going back after that still needs the database copy restored first. Otherwise `noli update` prints the steps for this attempt:

- To keep the new version, run `noli update --resolve`. It clears the attempt.
- To go back, stop the service, restore the database copy the new version took before migrating (`statev2.sqlite.pre-migration-v<number>` beside the database, when the update names one), then run the previous version's own `noli update --rollback`. It switches `current` back, clears the attempt and restarts the service.

The service logs, above, show why the new version did not start.

## Can I update it from another machine?

Yes, from any machine paired to it. When a newer Noli is out, the bottom of the sidebar names the machine and shows **Update**. In **Settings → Environments**, each paired server under **Noli Mesh** says when a newer Noli is available and shows **Update**. **Update all** appears when more than one can update. When a connection fails because the server runs an older Noli, the notice under that machine offers **Update** as well.

The server starts `noli update --yes --release <version> --base-dir <its Noli home>`, for the version you clicked, on its own, outside the service, so restarting the service does not stop it: on Linux as a systemd user unit named `noli-update-<id>`, on macOS as a one-shot launch agent `codes.noli.update.<id>`. The row then shows the update until it ends. Logs: `journalctl --user -u 'noli-update-*'` on Linux, `~/Library/Logs/codes.noli.update.log` on macOS.

A server that cannot update from here says why instead of showing **Update**:

- it runs in a desktop app that cannot replace itself, such as a Flatpak: update the app on that machine. An AppImage or `Noli.app` updates from here, closing and reopening on that machine;
- it was not installed with `install.sh`, or it does not run as a service: update it on that machine;
- an earlier update did not finish: run `noli update` on that machine for the steps above.

The sidebar shows only updates that **Update** can install. Tools such as Claude Code and Codex show there too, for this machine and for every paired machine that gives you full control. Nothing installs until you choose it, and dismissing a notice hides it until the next version.

Asking for updates needs access management on the machine you ask from. The server answers only devices paired to it.
