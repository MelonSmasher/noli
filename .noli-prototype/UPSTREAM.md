# Keeping Noli current with T3 Code

Written 2026-12-11. This is the long-term plan for taking T3 Code's work into Noli: bug fixes, security fixes, performance work, interface changes and features. It continues section 14 of [PORT-PLAN.md](./PORT-PLAN.md), which holds the mechanics that already exist: the rename script, the `upstream-*` branches and the merge audit. Where the two differ, this document is the later one.

Conventions are the port plan's. `base:` is a path at upstream v0.1.15 (`4a68c841`). `[INFERENCE]` marks a conclusion that was not observed.

## 1. What was measured

**Upstream** (`pingdotgg/t3code`), read on 2026-12-11 from the local clone and from GitHub's public API:

| Fact                             | Value                                                                                                                                                                                      |
| -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Stable releases                  | 16 from v0.1.0 (2026-10-15) to v0.1.15 (2026-12-08): one every 3.6 days on average, 0 to 9 days apart                                                                                      |
| What a stable release is         | A nightly build's commit, promoted. v0.1.15 and `v0.1.15-nightly.20261208.5887` are the same commit. There are no release branches and no backports (`base:docs/operations/03_release.md`) |
| Nightly builds                   | About four a day                                                                                                                                                                           |
| Pace on `main`                   | 1,206 commits in the four days after v0.1.15, about 300 a day, from 129 authors                                                                                                            |
| Kind of change                   | 1,125 `fix`, 36 `feat`, 22 `perf`, 23 other. All but one commit has a conventional title. Every commit is squashed                                                                         |
| Paths changed in those four days | 2,790                                                                                                                                                                                      |
| Security advisories published    | None. A security fix arrives as an ordinary `fix` commit. Reports go to `security@t3.codes` (upstream's `SECURITY.md`)                                                                     |
| Protocol and storage             | Protocol version unchanged (2). Two new database migrations                                                                                                                                |

**The fork against that.** The edit counts are from the prototype's tree before the rename (`1c576ae2`); the rehearsal is spike S6, on the renamed tree.

| Fact                                    | Value                                                                                                                                                                                                                                |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Of upstream's 2,790 changed paths       | 2,311 (83%) are files the fork never touched. 255 are files the fork edited. 224 are files the fork deleted. 36 of the new files are in directories the fork removed                                                                 |
| Upstream files the fork edited          | 466, not counting the lockfile: 1,542 lines added, 28,797 removed                                                                                                                                                                    |
| Shape of those edits                    | 369 are cuts: 173 only remove lines and 196 add five lines or fewer. 57 more remove at least twice what they add. 40 are additions or rewrites                                                                                       |
| What was cut                            | A rough count by the words in the removed lines; a file can count more than once. T3 Connect, relay and T3 account 171; SSH 69; updater 69; Tailscale 61; telemetry 50; feedback 48; LAN pairing 36; mobile 22; removed harnesses 11 |
| Rehearsal merge of the newest nightly   | 138 conflicted paths, every one a file the fork edited: 132 content conflicts (30 of them in test files) and 6 deleted tests. Without the rename it was 314                                                                          |
| The fork's edit in the conflicted files | Of the 91 that could be matched by path: 89 cuts, 2 additions                                                                                                                                                                        |

**What follows:**

1. **Most of upstream's work arrives with no effort.** Five changed paths in six merge with nothing to decide.
2. **The cost is in what the fork removed, not in what it adds.** Almost every conflict is a place where the prototype cut lines out of a file that upstream keeps changing.
3. **A release is large.** At this pace each stable release carries roughly 1,100 commits [INFERENCE: one four-day window, 300 a day, 3.6 days]. Taking one has to be routine work an agent does unattended. Skipping one makes the next twice the size.
4. **Nothing announces a security fix.** It has to be found by where it lands.
5. **A release arrives as one commit** on `upstream-noli`. A regression inside it cannot be bisected on the fork's branches. The nightlies are the only finer steps there are.

## 2. Rules

1. **Take every stable release, within two days of its publication.** Never be more than one release behind. If Noli is two behind, the sync goes ahead of feature work. This starts now, during the port: v0.1.16 is due, and the port will span six to eight releases [INFERENCE].
2. **Upstream's code is the default.** Whatever upstream changes arrives unless a rule here stops it. No one reviews whether Noli wants a bug fix.
3. **Cut at a boundary, never inside a file.** A removed feature is removed where it is registered, or its service is replaced by one that does nothing, or its whole file is deleted. Lines are not cut out of a file upstream keeps (section 7).
4. **Add beside, never inside.** Noli's code lives in its own directories, and an upstream file gets one call into it (port plan, section 14). Every such call is listed in a registry that a gate checks.
5. **When upstream builds what Noli has, move to upstream's** (section 8).
6. **Rehearse every nightly; merge only stable releases.** A rehearsal is a throwaway merge that is measured and discarded.
7. **A sync is its own train.** What is waiting on `staging` is promoted first, then the release is merged and promoted alone. A failure is then upstream's change or its meeting with Noli's, never a feature that happened to land beside it.
8. **Nobody is asked,** except for the short list in section 9.

## 3. What happens at each release

One command, `scripts/upstream-sync.ts <tag>`, does steps 2 to 6. Spike S6 did them by hand.

1. **Notice.** A scheduled job on a development machine asks GitHub once a day for upstream's latest release. The product itself never does.
2. **Import.** Fetch the tag and the commits since the previous tag (`--shallow-exclude`), not the whole history. Commit the tag's tree on `upstream-stable`.
3. **Rename.** Run `scripts/rebrand.ts <tree> --tools-root <this checkout>` and commit the result on `upstream-noli`. The tools root supplies `gt` and the formatter; without it the catalogs are not re-keyed and nothing is formatted. The script also deletes every removed path, so upstream's edits to removed files never reach a merge.
4. **Report.** Write the release's report (section 10) from upstream's commit titles and paths.
5. **Promote what is waiting** (rule 7).
6. **Merge** `upstream-noli` into a branch `sync-<tag>` cut from `staging`, with `git rerere` on.
7. **Resolve by rule:**

   | Conflict                                           | Resolution                                                                                                                                                                                                                                                                    |
   | -------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
   | Upstream changed lines the fork cut                | Keep the cut. Put the file on the list for section 7: it should not have been cut in place                                                                                                                                                                                    |
   | Upstream changed a file around one of Noli's calls | Take upstream's file and put the one call back                                                                                                                                                                                                                                |
   | Upstream deleted or moved a file the fork edited   | Follow upstream and move Noli's call                                                                                                                                                                                                                                          |
   | A test file                                        | Take upstream's whole, or delete it whole. If upstream's whole file imports removed code (v0.1.16: relay, Connect), take the fork's whole and apply only upstream's changes to code the fork kept; re-add fork-only cases as a separate block. List upstream's cases left out |
   | The lockfile                                       | Never merged. Take upstream's, add Noli's dependencies again, reinstall                                                                                                                                                                                                       |
   | Both sides changed the same behaviour              | Section 8: prefer upstream's                                                                                                                                                                                                                                                  |

8. **Check.** Typecheck the whole repository; a merge is the one change that touches every package. Run the audit: removal gates, identity check, outbound capture against the allowed list, and the registry of Noli's calls. A new upstream file that calls removed code shows up as a type error. Fix it at the boundary, not in the new file.
9. **Decide** the new features (section 5) and write each decision down.
10. **Land** on `staging` with a merge commit, since a squash loses the rename the next sync merges from, then promote through the `staging → main` PR. This is where the tests run (port plan, section 18).
11. **Release** when the owner releases. The release notes and the About screen name the upstream release it contains.

**Rehearsals.** On a schedule, each new nightly goes through steps 2, 3, 4 and 6 on throwaway branches, then the typecheck and the gates. One line is recorded: conflicted paths, type errors, gate results. Because a stable release is a nightly's commit, its merge has then already been rehearsed. And when a release brings a regression, the rehearsal record says which nightly first showed it, which narrows about 1,100 commits to about 75 [INFERENCE: four nightlies a day].

## 4. How each kind of change gets in

Counts are for the four days after v0.1.15.

| Kind                         | How much                                           | How it arrives                                                      | What can hold it up                                                                          | What is done                                                                                                                                                                                                               |
| ---------------------------- | -------------------------------------------------- | ------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Bug fixes                    | 1,125 commits, 93%                                 | The merge                                                           | It lands in a file the fork cut into                                                         | Resolve by rule; shrink the cut (section 7)                                                                                                                                                                                |
| Performance work             | 22 commits                                         | The merge                                                           | It lands where Noli added a call                                                             | Noli's calls run once per turn, never per event, so they stay off the paths upstream tunes                                                                                                                                 |
| Interface changes            | 561 commits are scoped `web`                       | The merge                                                           | A screen the fork replaced; a decision control in the timeline; a new T3 name or logo        | A replaced screen is a whole Noli file, so upstream's edits to the old one are dropped. The identity check catches names. Section 5 covers timeline controls                                                               |
| Features                     | 36 commits                                         | The merge, then a decision                                          | It needs T3's services or something removed, or it overlaps a Noli subsystem                 | Section 5                                                                                                                                                                                                                  |
| Security fixes               | Not labelled                                       | The merge; one commit ahead of it when it cannot wait               | The title does not say so                                                                    | Section 6                                                                                                                                                                                                                  |
| Harness support              | 67 commits touch Claude, Codex or Antigravity code | The merge                                                           | A client release that breaks the merged adapter                                              | Mark it `broken` in the tool table (port plan, section 5.4). A new model is added to the model snapshot (port plan, section 6.5)                                                                                           |
| Dependencies, Electron, Node | 10 commits change a `package.json`                 | The merge, with the lockfile rebuilt                                | A new native dependency, which every shipped system must have; a new licence; a new call-out | The report lists them. The licences panel and the outbound capture cover the rest                                                                                                                                          |
| Database migrations          | 2                                                  | The merge                                                           | A Noli migration numbered in upstream's list (v0.1.17 reused 136 to 142)                     | Noli's go in `apps/server/src/persistence/NoliMigrations` with their own ledger, never in upstream's `Migrations`. Upstream's only go forward. What the updater's rollback does after one is an open item for workstream U |
| Protocol and contracts       | 52 commits; version unchanged                      | The merge                                                           | A version change means every paired machine and the mobile app move together                 | The report puts it first (port plan, workstream VC)                                                                                                                                                                        |
| Mobile                       | 71 commits                                         | Not here                                                            | Mobile is outside this repository                                                            | The mobile repository takes the same stable tag. Here those paths are on the removed list                                                                                                                                  |
| Documentation                |                                                    | `docs/internals` and `docs/operations` merge; user docs are removed |                                                                                              |                                                                                                                                                                                                                            |
| Tests                        | In most commits                                    | The merge                                                           |                                                                                              | They run at promotion                                                                                                                                                                                                      |

## 5. New features: keep, drop or adapt

The rule is fixed so that no release waits for an answer.

**Drop** a feature when it:

- needs a T3 account or a service T3 runs;
- serves something removed: T3 Connect, SSH environments, the Tailscale route, LAN pairing, telemetry or feedback;
- is for the mobile apps only.

**Adapt** a feature when it:

- gives a harness that is not qualified a way past the qualified-driver allowlist (`packages/contracts/src/qualifiedDrivers.ts`). Upstream's other drivers, and any driver upstream adds, are kept as upstream ships them and stay unreachable until the owner qualifies them (port plan, section 5.6);
- gives a second way to do what a Noli subsystem owns: sign-in and accounts, which account or model a turn uses, updates, pairing, forge credentials;
- adds a setting. Decide whether it is per machine or for the fleet (port plan, section 5.5).

**Keep** everything else as upstream ships it, under Noli's name, with upstream's default. Experimental features stay experimental.

A dropped feature is removed at its boundary and its files go on the removed list. Every decision is one line in the decisions file (section 10), so the next release does not decide it again.

The 36 features of the last four days, read by title only: about eight are dropped by rule, five need adapting and the rest are kept. Examples:

| Upstream feature                                                                                                                   | Decision                                             |
| ---------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| "new desktop installs can sign in to T3 Connect first" (#53061); "pair directly over T3 Connect" (#51174); relay alerting (#51949) | Drop: T3's service                                   |
| Four mobile-only features; the docs site's new layout (#53154)                                                                     | Drop here                                            |
| "a pending approval shows as one card" (#53224)                                                                                    | Adapt: a decision control in the timeline            |
| "make GPT-6.3 Astra the Codex default" (#53832); "add a provider straight from the model picker" (#51065)                          | Adapt: Noli's accounts and model selection own these |
| "linked environments are always on" (#52140); "group related threads across projects and machines" (#51000)                        | Adapt: they meet Mesh pairing                        |
| Citations, keybindings, thread menus, pull-request approval from the header, voice settings, pop-out windows, recordings           | Keep                                                 |

## 6. Security

**Finding the fixes.** Upstream publishes no advisories, so each report lists every commit that touches a security boundary:

| Boundary                               | Paths                                                               | Commits in four days |
| -------------------------------------- | ------------------------------------------------------------------- | -------------------- |
| Sessions, scopes, pairing              | `apps/server/src/auth`, `packages/client-runtime/src/authorization` | 9                    |
| Desktop IPC, preload, protocol handler | `apps/desktop/src/{ipc,electron,preload.ts}`                        | 8                    |
| The server's HTTP and WebSocket entry  | `apps/server/src/{server,ws}.ts`                                    | 16                   |
| MCP                                    | `apps/server/src/mcp`                                               | 39                   |

That is about 70 commits a release. An agent reads each one and answers two questions. Is it a security fix? Does the same flaw exist in Noli's own path: the Mesh ingress, the session a paired machine is given, the fleet route?

**Noli's exposure is not upstream's.** Noli's server listens on loopback only and is reached from another machine only through Mesh, by a paired controller. Fixes to LAN pairing and T3 Connect do not apply. Fixes to what a client renders (previews, agent output, file previews), to Electron IPC, to MCP sign-in, to signed file links and to webhooks apply in full.

**Timing.** Since v0.1.0 the longest wait between two stable releases has been nine days, so a fix reaches one within that. Noli takes the release within two.

**When it cannot wait.** This is the one exception to "stable releases only". When a commit on upstream's `main` closes a hole in a boundary Noli still has, take that one commit: run the rename over its tree and its parent's, apply the difference to `staging`, promote and release. The next stable release carries the same change and merges cleanly. The owner can ask for this; an agent proposes it when a rehearsal's report shows such a fix.

**Dependencies.** Run the package audit at every promotion. Noli may move to a newer patch release of the same Electron major before upstream does.

**Flaws found in upstream's code** go to upstream's security address, from the owner.

**Noli's own model.** Upstream's `SECURITY.md` lists who is trusted with what. Noli keeps the same table with its differences: the relay, LAN clients and T3 accounts are gone; a Mesh controller and a fleet peer are added. Re-read upstream's file at every merge.

## 7. Making each release cheaper

Section 1 shows where the cost is: cuts made inside files that upstream keeps changing. The rehearsal's conflict list is the worklist. Take it worst file first, and give each file one of these:

1. **A service that does nothing.** Where the fork cut calls to a removed subsystem out of a kept file, put upstream's lines back and give the subsystem an implementation that does nothing. T3's subsystems are Effect services, so this is a different layer and no edit to any caller. Example: `base:apps/server/src/telemetry/AnalyticsService.ts:110`, which the prototype deleted along with its calls in the files that used it. A call upstream adds later then compiles and does nothing. This fits telemetry, update checks, feedback and the non-visual half of T3 Connect.
2. **A whole Noli file.** Where the fork rewrote most of a file, delete upstream's and mount a Noli file from one line. 35 files have 200 or more changed lines; `apps/web/src/components/settings/ConnectionsSettings.tsx` has 1,645.
3. **Removal at the mount point.** For the interface of a removed feature, remove its route or its entry in a list and delete its files. Leave the files around it alone.
4. **Whole tests.** Never trim an upstream test file. Keep it whole or delete it whole. 30 of the 132 content conflicts are in tests.
5. **Root files.** `README.md` and `AGENTS.md` become Noli's own, and the rename moves upstream's copies aside so that their changes can still be read. Noli's settings in `vite.config.ts` move to a file it imports. The lockfile is rebuilt, never merged.

**The gate changes with this.** The removal gate today requires that removed names are absent. It must instead require that the do-nothing services are the ones wired in, and that the outbound capture is clean.

**What this costs, accepted:** code that is never used ships in the app, and the outbound capture becomes the guarantee that nothing calls home. The sending code and its dependencies stay deleted; only the interface remains.

**Target:** a rehearsal conflicts in fewer than 30 paths. This is a target, not a prediction.

## 8. When upstream builds what Noli has

Every line Noli owns in a place upstream is also building is paid for at every release. So when upstream ships its own version of a Noli feature, Noli moves to upstream's and deletes its own, unless Noli's does something the owner uses that upstream's does not. The decision is written in the decisions file.

Areas to watch, each of which upstream touched in the last four days or already has: accounts and sign-in, default models and model choice, linked environments and threads across machines, the updater, voice, scheduled tasks and workflows, managed policy. Each report lists the features that touch them.

## 9. What stops for the owner

- Upstream changes its licence or its trademark terms.
- A kept feature starts to need a T3 account, and no boundary can separate it.
- A harness changes how it signs in, so the qualification profiles need a new sign-in.
- Publishing a release (port plan, section 18.3).

Nothing else waits. If upstream stops, or its core comes to depend on T3's services, Noli continues from the last release it took. Rule 4 is what keeps that possible.

**Giving back** is the owner's choice and is not assumed. Agents never push to upstream or open anything there. Upstream appears to gate outside contributions with a vouching step [INFERENCE from the names of `base:.github/workflows/pr-vouch.yml` and `issue-vouch.yml`; not read]. If the owner wants it, the useful contributions are fixes found in kept code, and extension points that would let Noli delete one of its calls.

## 10. Records and targets

Kept in `.noli-prototype/upstream/`, which the rename leaves alone:

| File               | Content                                                                                                                                                                                                                                                      |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `LEDGER.md`        | One row per stable release: tag, date published, date merged, commits, conflicted paths, upstream files Noli edits, features kept, dropped and adapted, protocol change                                                                                      |
| `reports/<tag>.md` | Generated. Commits by kind and area; features; the security list of section 6; migrations; protocol and contract changes; new settings; new dependencies; changes to the three harnesses; changes around Noli's calls; new destinations and names; conflicts |
| `decisions.md`     | One line per feature: keep, drop or adapt, and why                                                                                                                                                                                                           |
| `seams.json`       | Every call from an upstream file into Noli's code: file, symbol, purpose. The gate fails when one is missing after a merge                                                                                                                                   |
| `rehearsals.md`    | One line per nightly                                                                                                                                                                                                                                         |

**Targets:**

- A stable release is on `staging` within two days of its publication.
- Noli is never more than one release behind.
- Conflicted paths per release fall from 138 to under 30.
- The owner's time per release is none, outside section 9.

## 11. Work this adds, in order

All of it is workstream UA.

1. `scripts/upstream-sync.ts`: steps 2 to 6 of section 3 as one command.
2. The report generator and the files of section 10.
3. The scheduled rehearsal of each nightly.
4. Merge v0.1.16 when it is published, before more port work lands in the conflicted files.
5. The work of section 7, worst file first, until the target is met. Do it early: every port feature that lands first makes these files harder to change [INFERENCE].
6. The registry of Noli's calls and its gate; the removal gate rewritten as section 7 says.
7. The upstream release named in the About screen and the release notes.
8. Noli's security model (section 6).

## 12. Assumed, not asked

- Every stable release is taken, within two days, starting with v0.1.16 and during the port.
- Nightlies are rehearsed and never merged.
- A single security fix may be taken ahead of a stable release (section 6). This is an exception to "stable releases only".
- Removed subsystems become services that do nothing where that avoids cutting into upstream's files (section 7). The source then still contains calls to a telemetry service that cannot send. This changes the form of the prototype's removal, not its effect.
- When upstream ships its own version of a Noli feature, Noli moves to it (section 8).
- No contribution is made upstream.
