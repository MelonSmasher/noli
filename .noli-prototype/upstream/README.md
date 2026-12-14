# Upstream records

Records and tools of [UPSTREAM.md](../UPSTREAM.md). Run from the main checkout, with `.noli-prototype/env.sh` sourced. `origin` is this repository; add upstream once as a remote without its tags, which share Noli's version numbers: `git remote add --no-tags upstream https://github.com/pingdotgg/t3code.git`. A checkout without `next/upstream-stable` and `next/upstream-noli` seeds them from the last rename merged into `staging`.

- Take a stable release: `node scripts/upstream-sync.ts v0.1.16` (`--no-promote` skips promoting `staging` first; `--promote-anyway` merges after a failed promotion). It leaves the merge on `next/sync-<tag>` in the sibling `<checkout>-sync` worktree with the open conflicts, and writes `reports/<tag>.md`, a `LEDGER.md` row and the folded `rehearsals.md` lines here, uncommitted.
- Rehearse a nightly: `node scripts/upstream-sync.ts --rehearse [<nightly tag>|latest]`. Throwaway refs only; its line and report go to `~/.cache/noli-t3-prototype/upstream/`.
- A report alone: `node scripts/upstream-report.ts <from> <to> [--out <file>] [--merge-conflicts <conflicts json>]`; merges keep their conflicts in `~/.cache/noli-t3-prototype/upstream/conflicts/<tag>.json`.
- Daily rehearsal: copy `systemd/*` to `~/.config/systemd/user/`, fix `WorkingDirectory`, then `systemctl --user enable --now noli-upstream-rehearsal.timer`.
- `seams.json` lists every call from an upstream file into Noli's own code; `decisions.md` holds one line per upstream feature.
