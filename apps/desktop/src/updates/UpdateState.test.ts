// oxlint-disable effecttsgo/node-builtin-import -- Reconciliation reads and writes a real journal in a temp dir.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { it } from "@effect/vitest";
import type { UpdateManifest } from "@noli/shared/updateManifest";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import { afterEach, describe, expect } from "vite-plus/test";

import type { DiscoveredOffer } from "./UpdateDiscovery.ts";
import { installError } from "./UpdateInstall.ts";
import { Journal, uuidV7 } from "./UpdateJournal.ts";
import {
  appUpdateStatus,
  type BackendHealth,
  installRequestedRelease,
  isDesktopUpdatesError,
  reconcile,
  type ReconcileInput,
  resolveRecovery,
  UpdateState,
} from "./UpdateState.ts";

const temps: Array<string> = [];
afterEach(async () => {
  for (const dir of temps.splice(0)) await NodeFSP.rm(dir, { recursive: true, force: true });
});

const offer = (id: string, selfInstall = true): DiscoveredOffer => ({
  view: {
    id,
    version: "2.0.0",
    tag: "v2.0.0",
    releaseUrl: "https://github.com/MelonSmasher/noli/releases/tag/v2.0.0",
    publishedMs: null,
    selfInstall,
  },
  payload: {
    offerId: id,
    target: "linux-x86_64-appimage",
    platform: { url: "https://github.com/x", signature: "c2ln", name: "x", size: 4, sha256: "a" },
    rawManifest: {} as UpdateManifest,
  },
});

const newId = () => "install-id";

describe("appUpdateStatus", () => {
  it("offers a paired machine only what this app can install, and follows the install", () => {
    const state = new UpdateState("1.0.0", () => undefined);
    state.available = true;
    state.unresolved = false;
    state.finishCheck(1, { ok: true, offer: offer("a") });
    // Still finding out how it was installed.
    expect(appUpdateStatus(state.view)).toMatchObject({ canInstall: false, offer: "2.0.0" });
    state.update({ install: { kind: "self", requiresAdmin: true } });
    expect(appUpdateStatus(state.view).canInstall).toBe(false);
    state.update({ install: { kind: "self", requiresAdmin: false } });
    expect(appUpdateStatus(state.view)).toMatchObject({ canInstall: true, attempt: null });

    expect(state.admit("a", false, newId)._tag).toBe("Admitted");
    expect(appUpdateStatus(state.view).attempt).toEqual({ phase: "downloading", to: "2.0.0" });
    const before = appUpdateStatus(state.view);
    state.progress("install-id", "downloading", 2);
    // Each chunk is not a new status, or the pipe would carry every one.
    expect(Equal.equals(before, appUpdateStatus(state.view))).toBe(true);
    state.fail("install-id", installError("download", "offline"));
    expect(appUpdateStatus(state.view).attempt).toEqual({ phase: "failed", to: "2.0.0" });
    expect(appUpdateStatus(state.view).canInstall).toBe(true);
    // Every install is refused until that machine settles its journal, so none is offered.
    state.journalFailure("unreadable");
    expect(appUpdateStatus(state.view).canInstall).toBe(false);
    // The journal is read before the first check, so an offer arrives after this failure.
    state.finishCheck(2, { ok: true, offer: offer("b") });
    expect(appUpdateStatus(state.view)).toMatchObject({ canInstall: false, offer: "2.0.0" });
  });
});

describe("installRequestedRelease", () => {
  it.effect("installs what this app offers now, and nothing else a paired machine names", () =>
    Effect.gen(function* () {
      const state = new UpdateState("1.0.0", () => undefined);
      const installed: Array<string> = [];
      const request = (release: string) =>
        installRequestedRelease(release, state, (offerId) =>
          Effect.sync(() => {
            installed.push(offerId);
            return { ok: true } as const;
          }),
        );
      expect(yield* request("2.0.0")).toMatchObject({ ok: false });
      state.finishCheck(1, { ok: true, offer: offer("a") });
      expect(yield* request("1.9.0")).toMatchObject({ ok: false, code: "offer_changed" });
      expect(installed).toEqual([]);
      expect(yield* request("2.0.0")).toEqual({ ok: true });
      expect(installed).toEqual(["a"]);
    }),
  );
});

describe("UpdateState", () => {
  it("refuses a check until the updater has started", () => {
    const state = new UpdateState("1.0.0", () => undefined);
    const refused = state.requestCheck(false, null);
    expect(isDesktopUpdatesError(refused) && refused.code).toBe("check_unavailable");
    expect(state.view.checking).toBe(false);
    state.available = true;
    expect(state.requestCheck(false, null)).toBe(true);
    // A second click while checking joins the running check.
    expect(state.requestCheck(false, null)).toBe(false);
    expect(isDesktopUpdatesError(state.requestCheck(true, null))).toBe(true);
  });

  it("admits one install of the current offer and refuses stale or busy requests", () => {
    const state = new UpdateState("1.0.0", () => undefined);
    state.offer = offer("original");
    expect(state.admit("original", false, newId)).toEqual({
      _tag: "Refused",
      result: { ok: false, code: "unresolved_attempt" },
    });
    state.unresolved = false;
    expect(state.admit("old", false, newId)).toEqual({
      _tag: "Refused",
      result: { ok: false, code: "offer_changed" },
    });
    expect(state.admit("original", true, newId)).toEqual({
      _tag: "Refused",
      result: { ok: false, code: "busy" },
    });

    const admitted = state.admit("original", false, newId);
    expect(admitted._tag).toBe("Admitted");
    expect(state.view.operation).toMatchObject({ offerId: "original", phase: "downloading" });
    expect(state.admit("original", false, newId)._tag).toBe("AlreadyRunning");

    // A newer offer published mid-install waits for the running one.
    state.offer = offer("newer");
    expect(state.admit("newer", false, newId)).toEqual({
      _tag: "Refused",
      result: { ok: false, code: "busy" },
    });

    // Quitting while downloading drops the install.
    expect(state.cancelStaging()).toBe(true);
    expect(admitted._tag === "Admitted" && admitted.active.cancel.signal.aborted).toBe(true);
    expect(state.view.operation).toBeNull();

    state.offer = offer("link-only", false);
    expect(state.admit("link-only", false, newId)).toEqual({
      _tag: "Refused",
      result: { ok: false, code: "unavailable" },
    });
  });
});

interface Fixture {
  readonly dir: string;
  readonly install: string;
  readonly journal: Journal;
  readonly backupPath: string;
}

const prepare = (from: string, to: string) =>
  Effect.promise(async (): Promise<Fixture> => {
    const dir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "noli-update-state-"));
    temps.push(dir);
    const install = NodePath.join(dir, "Noli.AppImage");
    await NodeFSP.writeFile(install, "old executable");
    const journal = Journal.for(
      { package: "appimage", root: install, executable: install },
      null,
      "linux",
    )!;
    const lock = await journal.lock();
    const attempt = await lock.start(uuidV7(), "offer", from, to);
    await lock.release();
    await NodeFSP.rm(install);
    await NodeFSP.writeFile(install, "new executable");
    return { dir, install, journal, backupPath: attempt.backup_path };
  });

const exists = (path: string) =>
  NodeFSP.lstat(path).then(
    () => true,
    () => false,
  );

/** Runs reconcile; `onConfirming` fires once the attempt is persisted as confirming. */
const run = Effect.fn(function* (
  fixture: Fixture,
  version: string,
  input: {
    readonly health: BackendHealth;
    readonly rendererReady?: boolean;
    readonly readyOnConfirming?: boolean;
    readonly timeOutOnConfirming?: boolean;
  },
) {
  let sawConfirming = false;
  const ready = Promise.withResolvers<void>();
  const deadline = Promise.withResolvers<void>();
  let rendererReady = input.rendererReady === true;
  if (rendererReady) ready.resolve();
  const state = new UpdateState(version, (view) => {
    if (view.operation?.phase !== "confirming") return;
    sawConfirming = true;
    if (input.readyOnConfirming === true) {
      rendererReady = true;
      ready.resolve();
    }
    if (input.timeOutOnConfirming === true) deadline.resolve();
  });
  const reconcileInput: ReconcileInput = {
    state,
    journal: fixture.journal,
    version,
    rendererReady: Effect.promise(() => ready.promise),
    isRendererReady: Effect.sync(() => rendererReady),
    health: Effect.succeed(input.health),
    deadline: Effect.promise(() => deadline.promise),
  };
  yield* reconcile(reconcileInput);
  return { state, sawConfirming };
});

describe("reconcile", () => {
  it.effect("confirms the new build once its window and server are ready, then cleans up", () =>
    Effect.gen(function* () {
      const fixture = yield* prepare("1.0.0", "2.0.0");
      const { state } = yield* run(fixture, "2.0.0", {
        health: { _tag: "Connected", serverVersion: "2.0.0" },
        readyOnConfirming: true,
      });
      expect(state.view.completed).toEqual({ fromVersion: "1.0.0", version: "2.0.0" });
      expect(state.unresolved).toBe(false);
      expect(yield* Effect.promise(() => exists(fixture.backupPath))).toBe(false);
      expect(yield* Effect.promise(() => fixture.journal.read())).toBeNull();
      expect(yield* Effect.promise(() => NodeFSP.readdir(fixture.dir))).toEqual(["Noli.AppImage"]);
    }),
  );

  it.effect("records a server on the wrong version and never rolls back or replays", () =>
    Effect.gen(function* () {
      const fixture = yield* prepare("1.0.0", "2.0.0");
      const { state, sawConfirming } = yield* run(fixture, "2.0.0", {
        health: { _tag: "Connected", serverVersion: "1.0.0" },
        rendererReady: true,
      });
      expect(sawConfirming).toBe(true);
      const persisted = yield* Effect.promise(() => fixture.journal.read());
      expect(persisted?.phase).toBe("health_failed");
      expect(persisted?.message).toContain("reported 1.0.0, not Noli 2.0.0");
      expect(state.view.recovery?.state).toBe("health_failed");
      expect(state.view.operation).toBeNull();
      expect(state.view.completed).toBeNull();
      expect(yield* Effect.promise(() => NodeFSP.readFile(fixture.backupPath, "utf8"))).toBe(
        "old executable",
      );
      expect(yield* Effect.promise(() => NodeFSP.readFile(fixture.install, "utf8"))).toBe(
        "new executable",
      );
    }),
  );

  it.effect("does not confirm a healthy server while the window never became ready", () =>
    Effect.gen(function* () {
      const fixture = yield* prepare("1.0.0", "2.0.0");
      yield* run(fixture, "2.0.0", {
        health: { _tag: "Connected", serverVersion: "2.0.0" },
        timeOutOnConfirming: true,
      });
      const persisted = yield* Effect.promise(() => fixture.journal.read());
      expect(persisted?.phase).toBe("health_failed");
      expect(persisted?.message).toContain("window did not become ready");
      expect(yield* Effect.promise(() => exists(fixture.backupPath))).toBe(true);
    }),
  );

  it.effect("reports an interrupted install when the old build is still running", () =>
    Effect.gen(function* () {
      const fixture = yield* prepare("1.0.0", "2.0.0");
      const { state, sawConfirming } = yield* run(fixture, "1.0.0", {
        health: { _tag: "Connected", serverVersion: "1.0.0" },
        rendererReady: true,
      });
      expect(sawConfirming).toBe(false);
      expect((yield* Effect.promise(() => fixture.journal.read()))?.phase).toBe("interrupted");
      expect(state.view.recovery?.state).toBe("interrupted");
      expect(state.unresolved).toBe(true);

      const other = yield* prepare("1.0.0", "2.0.0");
      yield* run(other, "3.0.0", { health: { _tag: "Connected", serverVersion: "3.0.0" } });
      const mismatch = yield* Effect.promise(() => other.journal.read());
      expect(mismatch?.phase).toBe("health_failed");
      expect(mismatch?.message).toContain("does not match");
    }),
  );

  it.effect("keeps a dismissible attempt when cleanup fails, and dismissing keeps the backup", () =>
    Effect.gen(function* () {
      const fixture = yield* prepare("1.0.0", "2.0.0");
      // A file where the backup folder should be makes the cleanup fail.
      const backupDir = NodePath.dirname(fixture.backupPath);
      yield* Effect.promise(async () => {
        await NodeFSP.rm(backupDir, { recursive: true });
        await NodeFSP.writeFile(backupDir, "unexpected entry");
      });
      const { state } = yield* run(fixture, "2.0.0", {
        health: { _tag: "Connected", serverVersion: "2.0.0" },
        rendererReady: true,
      });
      const persisted = yield* Effect.promise(() => fixture.journal.read());
      expect(persisted?.phase).toBe("health_failed");
      expect(state.view.recovery?.state).toBe("health_failed");

      yield* resolveRecovery(state, fixture.journal, persisted!.id);
      expect(state.view.recovery).toBeNull();
      expect(state.unresolved).toBe(false);
      expect(yield* Effect.promise(() => fixture.journal.read())).toBeNull();
      expect(yield* Effect.promise(() => exists(backupDir))).toBe(true);
    }),
  );

  it.effect("refuses to resolve an attempt that is not the one shown", () =>
    Effect.gen(function* () {
      const state = new UpdateState("1.0.0", () => undefined);
      const error = yield* resolveRecovery(state, null, "other").pipe(Effect.flip);
      expect(error.code).toBe("unresolved_attempt");
    }),
  );
});
