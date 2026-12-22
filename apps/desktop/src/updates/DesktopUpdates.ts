/**
 * Noli's desktop updater in the Electron main process (port plan, section 8.2): checks a pinned,
 * signed release feed on a schedule, installs only on the user's request, and confirms the new
 * build on its next start. Decisions live in `UpdateState.ts`; this service wires them to the
 * window, the backend pool and the app's lifecycle.
 */
import type {
  DesktopAppUpdateStatus,
  DesktopUpdateInstallResult,
  DesktopUpdateView,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import type { UpdateFeed } from "@noli/shared/updateFeed";
import type { UpdateTarget } from "@noli/shared/updateManifest";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { HttpClient } from "effect/http";
import { msg } from "gt-i18n";

import * as DesktopEnvironment from "../app/DesktopEnvironment.ts";
import { relaunchArguments } from "../app/DesktopLifecycle.ts";
import * as DesktopManagedPolicy from "../app/DesktopManagedPolicy.ts";
import { makeComponentLogger } from "../app/DesktopObservability.ts";
import * as DesktopState from "../app/DesktopState.ts";
import * as DesktopTelemetryPublisher from "../telemetry/DesktopTelemetryPublisher.ts";
import * as DesktopAppSettings from "../settings/DesktopAppSettings.ts";
import { resolveUserDataPath } from "../app/DesktopUserData.ts";
import * as DesktopBackendManager from "../backend/DesktopBackendManager.ts";
import * as DesktopBackendPool from "../backend/DesktopBackendPool.ts";
import * as ElectronApp from "../electron/ElectronApp.ts";
import * as ElectronDialog from "../electron/ElectronDialog.ts";
import * as ElectronWindow from "../electron/ElectronWindow.ts";
import { m } from "../i18n/messages.ts";
import { UPDATES_SAVE_DRAFTS_CHANNEL, UPDATES_STATE_CHANNEL } from "../ipc/channels.ts";
import {
  channelView,
  determiningChannel,
  detectInstall,
  type FileIdentity,
  fileIdentity,
  type InstallProbe,
  type UpdateChannel,
} from "./UpdateChannel.ts";
import {
  CADENCE_MS,
  configuredFeed,
  type DiscoveredOffer,
  discover,
  fetchError,
  isUpdateFetchError,
  retryDelayMs,
  type UpdateFetchError,
} from "./UpdateDiscovery.ts";
import {
  checkImageIdentity,
  downloadAndVerify,
  handoff,
  installError,
  type InstallError,
  isInstallError,
  placeAppImage,
  placeMacApp,
  relaunch,
  type Replacement,
  sweepReplacements,
} from "./UpdateInstall.ts";
import { type Attempt, isJournalError, isRecoveryPhase, Journal, uuidV7 } from "./UpdateJournal.ts";
import {
  type ActiveInstall,
  appUpdateStatus,
  type BackendHealth,
  DesktopUpdatesError,
  isDesktopUpdatesError,
  HEALTH_TIMEOUT,
  installRequestedRelease,
  reconcile,
  resolveRecovery,
  UpdateState,
} from "./UpdateState.ts";

const { logInfo, logWarning } = makeComponentLogger("desktop-updates");

const FIRST_CHECK_DELAY = Duration.seconds(3);
const SAVE_DRAFTS_TIMEOUT = Duration.seconds(10);
const ENVIRONMENT_PATH = "/.well-known/noli/environment";

export class DesktopUpdates extends Context.Service<
  DesktopUpdates,
  {
    readonly getState: Effect.Effect<DesktopUpdateView>;
    readonly check: Effect.Effect<DesktopUpdateView, DesktopUpdatesError>;
    /** Accepts once the install is admitted; progress is published as state. */
    readonly install: (offerId: string) => Effect.Effect<DesktopUpdateInstallResult>;
    readonly resolveRecovery: (
      attemptId: string,
    ) => Effect.Effect<DesktopUpdateView, DesktopUpdatesError>;
    /** The renderer registered (or dropped) its draft saver; this also marks it ready. */
    readonly setRendererReady: (ready: boolean) => Effect.Effect<void>;
    readonly draftsSaved: (requestId: string, ok: boolean) => Effect.Effect<void>;
    /** Persists the per-install choice; refused while the managed policy turns updates off. */
    readonly setAutomaticChecks: (
      enabled: boolean,
    ) => Effect.Effect<DesktopUpdateView, DesktopUpdatesError>;
  }
>()("@noli/desktop/updates/DesktopUpdates") {}

interface UpdaterConfig {
  readonly feed: UpdateFeed | UpdateFetchError;
  readonly channel: UpdateChannel;
  readonly target: UpdateTarget | null;
  readonly journal: Journal | null;
  readonly identity: FileIdentity | null;
  readonly probe: InstallProbe;
  /** Set when updates are off; checks are refused with it. */
  readonly offReason: string | null;
}

const describe = (error: unknown) => (error instanceof Error ? error.message : String(error));

const ServerVersion = Schema.Struct({ serverVersion: Schema.String });

export const layer = Layer.effect(
  DesktopUpdates,
  Effect.gen(function* () {
    const environment = yield* DesktopEnvironment.DesktopEnvironment;
    const managedPolicy = yield* DesktopManagedPolicy.DesktopManagedPolicy;
    const desktopState = yield* DesktopState.DesktopState;
    const pool = yield* DesktopBackendPool.DesktopBackendPool;
    const electronWindow = yield* ElectronWindow.ElectronWindow;
    const electronApp = yield* ElectronApp.ElectronApp;
    const electronDialog = yield* ElectronDialog.ElectronDialog;
    const httpClient = yield* HttpClient.HttpClient;
    const appSettings = yield* DesktopAppSettings.DesktopAppSettings;
    const publisher = yield* DesktopTelemetryPublisher.DesktopTelemetryPublisher;
    const path = yield* Path.Path;
    const scope = yield* Scope.Scope;
    const env = yield* HostProcess.Environment;
    const executablePath = yield* HostProcess.ExecutablePath;
    const argv = yield* HostProcess.Arguments;
    const runSync = Effect.runSyncWith(yield* Effect.context<never>());
    const version = environment.appVersion;

    const sendToMain = (channel: string, payload: unknown) =>
      runSync(
        electronWindow.main.pipe(
          Effect.map((main) => {
            if (Option.isSome(main) && !main.value.webContents.isDestroyed()) {
              main.value.webContents.send(channel, payload);
              return true;
            }
            return false;
          }),
        ),
      );

    let published: DesktopAppUpdateStatus | null = null;
    const state = new UpdateState(version, (view) => {
      sendToMain(UPDATES_STATE_CHANNEL, view);
      const status = appUpdateStatus(view);
      // Each downloaded chunk changes the view; a paired machine only follows the phases.
      if (published !== null && Equal.equals(published, status)) return;
      published = status;
      runSync(publisher.publishAppUpdate(status));
    });
    const rendererReady = yield* SubscriptionRef.make(false);
    const automaticChecks = yield* SubscriptionRef.make(true);
    const checkRequests = yield* Queue.sliding<void>(1);
    const pendingDrafts = new Map<string, Deferred.Deferred<boolean>>();
    let config: UpdaterConfig | null = null;

    const saveDrafts = Effect.gen(function* () {
      const requestId = uuidV7();
      const reply = yield* Deferred.make<boolean>();
      pendingDrafts.set(requestId, reply);
      // Without a window there are no unsent drafts to lose.
      if (!sendToMain(UPDATES_SAVE_DRAFTS_CHANNEL, requestId)) return true;
      const saved = yield* Deferred.await(reply).pipe(Effect.timeoutOption(SAVE_DRAFTS_TIMEOUT));
      return Option.getOrElse(saved, () => false);
    }).pipe(Effect.ensuring(Effect.sync(() => pendingDrafts.clear())));

    // Startup leaves `Starting` once the primary backend is ready (and the window exists) or failing.
    const backendHealth: Effect.Effect<BackendHealth> = Effect.gen(function* () {
      const startup = yield* SubscriptionRef.changes(desktopState.primaryBackendStartup).pipe(
        Stream.filter((current) => current._tag !== "Starting"),
        Stream.runHead,
      );
      if (Option.isNone(startup)) {
        return { _tag: "Failed", reason: m(msg("The bundled server stopped.")) };
      }
      if (startup.value._tag === "Failing") return { _tag: "Failed", reason: startup.value.reason };
      const current = yield* (yield* pool.primary).currentConfig;
      if (Option.isNone(current)) {
        return { _tag: "Failed", reason: m(msg("The bundled server has no address.")) };
      }
      const descriptor = yield* httpClient
        .get(new URL(ENVIRONMENT_PATH, current.value.httpBaseUrl))
        .pipe(
          Effect.flatMap((response) => response.json),
          Effect.flatMap(Schema.decodeUnknownEffect(ServerVersion)),
          Effect.timeout(Duration.seconds(30)),
          Effect.result,
        );
      return descriptor._tag === "Success"
        ? { _tag: "Connected", serverVersion: descriptor.success.serverVersion }
        : { _tag: "Failed", reason: describe(descriptor.failure) };
    });

    // Waits for the next scheduled check while automatic checks are on; while off, only a
    // requested check runs, and turning them on schedules one a few seconds later.
    const nextScheduledCheck = Effect.fn("DesktopUpdates.nextScheduledCheck")(function* (
      delay: Duration.Duration,
    ) {
      if (yield* SubscriptionRef.get(automaticChecks)) return yield* Effect.sleep(delay);
      yield* SubscriptionRef.changes(automaticChecks).pipe(
        Stream.filter((enabled) => enabled),
        Stream.runHead,
      );
      yield* Effect.sleep(FIRST_CHECK_DELAY);
    });

    const schedule = Effect.fn("DesktopUpdates.schedule")(function* (current: UpdaterConfig) {
      // Defaults apply until the settings file is read; never check on them.
      yield* appSettings.loaded;
      const enabled = (yield* appSettings.get).updateChecksEnabled;
      yield* SubscriptionRef.set(automaticChecks, enabled);
      state.update({ automaticChecks: { enabled, lockedReason: null } });
      let delay = FIRST_CHECK_DELAY;
      let streak = 0;
      for (;;) {
        const woke = yield* Effect.raceFirst(
          Queue.take(checkRequests).pipe(Effect.as("request" as const)),
          nextScheduledCheck(delay).pipe(Effect.as("schedule" as const)),
        );
        if (woke === "schedule" && !(yield* SubscriptionRef.get(automaticChecks))) continue;
        if (!state.view.checking) state.update({ checking: true });
        const result = yield* Effect.tryPromise({
          try: () => {
            if (isUpdateFetchError(current.feed)) throw current.feed;
            return discover(current.feed, version, current.target, current.channel.kind === "self");
          },
          catch: (error) => (isUpdateFetchError(error) ? error : fetchError(describe(error))),
        }).pipe(Effect.result);
        // A click that arrived during this check belongs to it, not to a second check.
        yield* Queue.clear(checkRequests);
        const now = yield* Clock.currentTimeMillis;
        if (result._tag === "Success") {
          streak = 0;
          state.finishCheck(now, { ok: true, offer: result.success });
          delay = Duration.millis(CADENCE_MS);
        } else {
          streak += 1;
          const wait = retryDelayMs(streak, result.failure.retryAfterMs);
          state.finishCheck(now, {
            ok: false,
            message: result.failure.message,
            retryAtMs: now + wait,
          });
          delay = Duration.millis(wait);
        }
      }
    });

    const step = <A>(stage: InstallError["stage"], run: () => Promise<A>) =>
      Effect.tryPromise({
        try: run,
        catch: (error) => (isInstallError(error) ? error : installError(stage, describe(error))),
      });

    const runInstall = Effect.fn("DesktopUpdates.runInstall")(function* (
      active: ActiveInstall,
      offer: DiscoveredOffer,
    ) {
      const { id } = active;
      const current = config;
      if (current === null) {
        return yield* installError("install", m(msg("No recognized install path.")));
      }
      const { channel, journal, feed } = current;
      const payload = offer.payload;
      if (
        channel.kind !== "self" ||
        journal === null ||
        isUpdateFetchError(feed) ||
        payload === null
      ) {
        return yield* installError("install", m(msg("No recognized install path.")));
      }
      if (channel.requiresAdmin) {
        return yield* installError(
          "install",
          m(
            msg`Your user can't replace ${{ bundle: "Noli.app" }} in its folder. Move Noli to a folder you can write, such as Applications in your home folder, or install the update from the release page.`,
          ),
        );
      }
      const { install } = channel;
      const size = payload.platform.size;

      const staged = yield* step("download", async () => {
        const lock = await journal.lock().catch((error: unknown) => {
          throw installError(
            "install",
            isJournalError(error) && error.code === "EWOULDBLOCK"
              ? m(
                  msg(
                    "Another Noli process owns this installation's update. Wait for it to finish and try again.",
                  ),
                )
              : describe(error),
          );
        });
        try {
          const existing = await lock.read().catch((error: unknown) => {
            throw installError("install", describe(error), true);
          });
          if (existing !== null) {
            throw installError(
              "install",
              m(
                msg(
                  "A previous desktop update must be reconciled first. Reopen Noli to review the update.",
                ),
              ),
              true,
              isRecoveryPhase(existing.phase) ? existing : null,
            );
          }
          return await lock.stage();
        } catch (error) {
          await lock.release();
          throw error;
        }
      });
      let replacement: Replacement | null = null;
      const cleanup = Effect.promise(async () => {
        await replacement?.discard().catch(() => undefined);
        await staged.discard().catch(() => undefined);
      });

      yield* Effect.gen(function* () {
        yield* step("download", async () => {
          await checkImageIdentity(install.executable, current.identity);
          await downloadAndVerify({
            feed,
            payload,
            version: offer.view.version,
            path: staged.path,
            signal: active.cancel.signal,
            onProgress: (bytes) => state.progress(id, "downloading", bytes),
            onVerifying: () => state.progress(id, "verifying", size),
          });
        });
        replacement = yield* step("verify", () =>
          install.package === "appimage"
            ? placeAppImage(staged.path, install)
            : placeMacApp(staged.path, install, feed.qualificationPort !== null),
        );
        if (!state.isActive(id)) return;

        state.progress(id, "saving_drafts", size);
        if (!(yield* saveDrafts)) {
          return yield* installError(
            "drafts",
            m(
              msg(
                "Drafts or attachments could not be saved. Noli stayed open; fix draft storage before trying again.",
              ),
            ),
          );
        }

        state.progress(id, "installing", size);
        const instances = yield* pool.list;
        const running = yield* Effect.filter(instances, (instance) =>
          instance.snapshot.pipe(Effect.map((snapshot) => snapshot.desiredRunning)),
        );
        yield* Effect.forEach(
          instances,
          (instance) => instance.stop({ timeout: DesktopBackendManager.BACKEND_QUIT_STOP_TIMEOUT }),
          { concurrency: "unbounded", discard: true },
        );
        const handedOff = yield* step("install", () =>
          handoff({
            staged,
            replacement: replacement!,
            install,
            identity: current.identity,
            attemptId: id,
            offerId: offer.view.id,
            fromVersion: version,
            toVersion: offer.view.version,
            redetect: () => detectInstall(current.probe).then((detected) => detected.install),
          }),
        ).pipe(
          Effect.tapError(() =>
            Effect.forEach(running, (instance) => instance.start, {
              concurrency: "unbounded",
              discard: true,
            }),
          ),
        );

        state.progress(id, "restarting", size);
        // The recorded attempt now fences other installers; the new build reconciles it.
        yield* Effect.promise(() => handedOff.lock.release());
        const switches = relaunchArguments(argv, environment.isDevelopment);
        const relaunched = yield* step("relaunch", () =>
          relaunch(install, env, process.pid, switches),
        ).pipe(Effect.result);
        if (relaunched._tag === "Failure") {
          yield* relaunchFailed(current, id, handedOff.attempt, relaunched.failure.message);
        } else {
          yield* logInfo("desktop update installed; relaunching", {
            fromVersion: version,
            version: offer.view.version,
          });
        }
        yield* electronApp.quit;
      }).pipe(Effect.ensuring(cleanup));
    });

    const relaunchFailed = Effect.fn("DesktopUpdates.relaunchFailed")(function* (
      current: UpdaterConfig,
      id: string,
      attempt: Attempt,
      reason: string,
    ) {
      const explanation = m(
        msg`Noli installed the update but could not reopen it: ${{ reason }}. Open Noli again to continue.`,
      );
      const failed: Attempt = {
        ...attempt,
        phase: "relaunch_failed",
        message: explanation,
        updated_ms: yield* Clock.currentTimeMillis,
      };
      const journal = current.journal;
      if (journal !== null) {
        yield* Effect.tryPromise({
          try: async () => {
            const lock = await journal.lockExisting();
            try {
              const recorded = await lock.read();
              if (recorded?.id === failed.id && recorded.phase === "handoff") {
                await lock.write(failed);
              }
            } finally {
              await lock.release();
            }
          },
          catch: describe,
        }).pipe(
          Effect.catch((error) =>
            logWarning("could not persist desktop relaunch failure", { error }),
          ),
        );
      }
      state.fail(id, installError("relaunch", explanation, true, failed));
      yield* electronDialog.showErrorBox(m(msg("Noli updated. Open it again")), explanation);
    });

    const start = Effect.gen(function* () {
      const policy = yield* managedPolicy.read.pipe(Effect.result);
      const offReason =
        policy._tag === "Failure"
          ? m(msg("Noli could not read this machine's managed policy, so in-app updates are off."))
          : policy.success?.document.limits?.updates?.mode === "off"
            ? m(
                msg`${{ organization: policy.success.document.organization }} manages Noli updates.`,
              )
            : null;
      const probe: InstallProbe = {
        platform: environment.platform,
        arch: environment.processArch,
        isPackaged: environment.isPackaged,
        appImagePath: Option.getOrNull(environment.appImagePath),
        executablePath,
        managedReason: offReason,
      };
      const dataDir = resolveUserDataPath(path, environment);
      const prepared = yield* Effect.promise(async () => {
        const detected = await detectInstall(probe);
        const journal =
          detected.install === null
            ? null
            : Journal.for(detected.install, dataDir, environment.platform);
        let sweepError: string | null = null;
        if (journal !== null && detected.install !== null) {
          const install = detected.install;
          await journal
            .cleanStaging(() => sweepReplacements(install))
            .catch((error: unknown) => {
              sweepError = describe(error);
            });
        }
        const identity =
          detected.channel.kind === "self"
            ? await fileIdentity(detected.channel.install.executable)
            : null;
        return { detected, journal, identity, sweepError };
      });
      if (prepared.sweepError !== null) {
        yield* logWarning("could not sweep desktop update staging", {
          error: prepared.sweepError,
        });
      }
      const feed = yield* Effect.try({
        try: () => configuredFeed(version, env),
        catch: (error) => (isUpdateFetchError(error) ? error : fetchError(describe(error))),
      }).pipe(Effect.catch((error) => Effect.succeed(error)));
      const current: UpdaterConfig = {
        feed,
        channel: prepared.detected.channel,
        target: prepared.detected.target,
        journal: prepared.journal,
        identity: prepared.identity,
        probe,
        offReason,
      };
      config = current;
      state.available = offReason === null;
      state.update({
        install: channelView(current.channel),
        ...(offReason === null
          ? {}
          : { automaticChecks: { enabled: false, lockedReason: offReason } }),
      });
      yield* Effect.all(
        [
          reconcile({
            state,
            journal: current.journal,
            version,
            rendererReady: SubscriptionRef.changes(rendererReady).pipe(
              Stream.filter((ready) => ready),
              Stream.runHead,
              Effect.asVoid,
            ),
            isRendererReady: SubscriptionRef.get(rendererReady),
            health: backendHealth,
            deadline: Effect.sleep(HEALTH_TIMEOUT),
            onConfirmed: (attempt) =>
              logInfo("Desktop update confirmed", {
                version: attempt.to_version,
                server_version: attempt.to_version,
              }),
          }),
          offReason === null ? schedule(current) : Effect.void,
        ],
        { concurrency: "unbounded", discard: true },
      );
    }).pipe(
      Effect.catchCause((cause) =>
        logWarning("desktop updater stopped", { cause }).pipe(
          Effect.andThen(
            Effect.sync(() => state.update({ install: channelView(determiningChannel()) })),
          ),
        ),
      ),
    );

    const install = Effect.fn("DesktopUpdates.install")(function* (offerId: string) {
      const admission = state.admit(offerId, yield* Ref.get(desktopState.quitting), uuidV7);
      // Re-publish the current offer even when the renderer missed the event that changed it.
      state.update({});
      if (admission._tag === "Refused") return admission.result;
      if (admission._tag === "AlreadyRunning") return { ok: true } as const;
      const { active, offer } = admission;
      yield* runInstall(active, offer).pipe(
        Effect.catch((error) => Effect.sync(() => state.fail(active.id, error))),
        Effect.forkIn(scope),
      );
      return { ok: true } as const;
    });

    yield* publisher.appUpdateRequests.pipe(
      Stream.runForEach((release) =>
        installRequestedRelease(release, state, install).pipe(
          Effect.flatMap((result) =>
            result.ok
              ? logInfo("installing an update a paired machine asked for", { release })
              : logWarning("refused an update a paired machine asked for", {
                  release,
                  code: result.code,
                }),
          ),
        ),
      ),
      Effect.forkScoped,
    );
    yield* Effect.forkScoped(start);
    yield* Effect.addFinalizer(() => Effect.sync(() => state.cancelStaging()));

    return DesktopUpdates.of({
      getState: Effect.sync(() => state.view),
      check: Effect.gen(function* () {
        const started = state.requestCheck(
          yield* Ref.get(desktopState.quitting),
          config?.offReason ?? null,
        );
        if (isDesktopUpdatesError(started)) return yield* started;
        if (started) yield* Queue.offer(checkRequests, undefined);
        return state.view;
      }),
      install,
      resolveRecovery: Effect.fn("DesktopUpdates.resolveRecovery")(function* (attemptId) {
        return yield* resolveRecovery(state, config?.journal ?? null, attemptId);
      }),
      setRendererReady: Effect.fn("DesktopUpdates.setRendererReady")(function* (ready) {
        yield* SubscriptionRef.set(rendererReady, ready);
      }),
      draftsSaved: Effect.fn("DesktopUpdates.draftsSaved")(function* (requestId, ok) {
        const reply = pendingDrafts.get(requestId);
        if (reply !== undefined) yield* Deferred.succeed(reply, ok);
      }),
      setAutomaticChecks: Effect.fn("DesktopUpdates.setAutomaticChecks")(function* (enabled) {
        const lockedReason = config?.offReason ?? null;
        if (lockedReason !== null) {
          return yield* new DesktopUpdatesError({
            code: "settings_unavailable",
            message: lockedReason,
          });
        }
        yield* appSettings.setUpdateChecksEnabled(enabled).pipe(
          Effect.tapError((cause) =>
            Effect.logWarning("Could not save the automatic update checks setting", { cause }),
          ),
          Effect.mapError(
            () =>
              new DesktopUpdatesError({
                code: "settings_unavailable",
                message: m(msg("Noli could not save this setting. Try again.")),
              }),
          ),
        );
        yield* SubscriptionRef.set(automaticChecks, enabled);
        state.update({ automaticChecks: { enabled, lockedReason: null } });
        return state.view;
      }),
    });
  }),
);
