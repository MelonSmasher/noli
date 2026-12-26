/**
 * Managed tools: read-only checks (jittered, every 15 minutes, and on request) and installs of an
 * exact offer, ported from Noli's `schedule_provider_cli_install` and `run_provider_cli_install`.
 * A tool's swap waits for provider work that is starting (`ProviderInstallationGate`). Open sessions
 * keep the release they started on, which its lease keeps on disk.
 */
import {
  isQualifiedDriver,
  type ManagedToolInstallPhase,
  type ManagedToolKey,
  type ManagedToolOperation,
  ManagedToolsError,
  type ManagedToolsInstallInput,
  type ManagedToolsState,
  type ManagedToolStatus,
  type ProviderInstanceId,
} from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import { configuredFeed } from "@noli/shared/updateFeed";
import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Random from "effect/Random";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";

import { compareSemverVersions } from "@noli/shared/semver";

import packageJson from "../../package.json" with { type: "json" };
import * as ProviderInstallationGate from "../provider/ProviderInstallationGate.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import { ServerSettingsService } from "../serverSettings.ts";
import { ManagedToolsStateRef } from "./managedExecutable.ts";
import * as ManagedToolStore from "./ManagedToolStore.ts";
import { admitOffer, installOffer } from "./offer.ts";
import { antigravitySource } from "./sources/antigravity.ts";
import { claudeCodeSource } from "./sources/claudeCode.ts";
import { codexSource } from "./sources/codex.ts";
import {
  DEFAULT_ENDPOINTS,
  type ManagedToolEndpoints,
  type ManagedToolRelease,
  type ManagedToolSource,
  ManagedToolSourceError,
} from "./sources/common.ts";
import { profileCliSources } from "./sources/profileClis.ts";
import { ghSource } from "./sources/gh.ts";
import { glabSource } from "./sources/glab.ts";
import { opencodeSource } from "./sources/opencode.ts";
import { BUNDLED_TOOL_COMPATIBILITY, type ManagedToolCompatibility } from "./toolCompatibility.ts";

const CHECK_INTERVAL = Duration.minutes(15);
const CHECK_JITTER_MS = 2 * 60_000;
const FIRST_CHECK_MAX_DELAY_MS = 60_000;
const MESSAGE_LIMIT = 512;

/** The provider drivers whose sessions run a tool, drained before it is swapped. */
const TOOL_DRIVERS: Record<ManagedToolKey, ReadonlyArray<string>> = {
  "claude-code": ["claudeAgent"],
  codex: ["codex"],
  antigravity: ["antigravity"],
  gh: [],
  glab: [],
  origin: [],
  cafe: [],
  gt: [],
  opencode: ["opencode"],
};

export interface ManagedToolsOptions {
  readonly sources: ReadonlyArray<ManagedToolSource>;
  readonly endpoints: ManagedToolEndpoints;
  readonly compatibility: ManagedToolCompatibility;
  /** A tool whose drivers are none of these is not listed, checked or installed. */
  readonly qualified: (driver: string) => boolean;
}

export class ManagedTools extends Context.Service<
  ManagedTools,
  {
    /** The current state, then every change: offers, checks and operation progress. */
    readonly state: Stream.Stream<ManagedToolsState>;
    readonly snapshot: Effect.Effect<ManagedToolsState>;
    /** Starts a check and answers with the state at once; checks never install. */
    readonly check: (tool?: ManagedToolKey) => Effect.Effect<ManagedToolsState>;
    /** Answers once the install of `offerId` is admitted; the work continues in the background. */
    readonly install: (
      input: ManagedToolsInstallInput,
    ) => Effect.Effect<ManagedToolOperation, ManagedToolsError>;
    readonly rollback: (
      tool: ManagedToolKey,
    ) => Effect.Effect<ManagedToolOperation, ManagedToolsError>;
    /** Stops a running install or rollback; the active release stays. */
    readonly cancel: (tool: ManagedToolKey) => Effect.Effect<void>;
  }
>()("noli/managedTools/ManagedTools") {}

const layerStateRef = Layer.effect(
  ManagedToolsStateRef,
  SubscriptionRef.make<ManagedToolsState>({ automaticChecks: true, tools: [] }),
);

interface OperationOutcome {
  readonly state: ManagedToolOperation["state"];
  readonly version: string | null;
  readonly message: string | null;
}

const truncate = (message: string) =>
  message.length > MESSAGE_LIMIT ? `${message.slice(0, MESSAGE_LIMIT - 1)}…` : message;

const installedRelease = (release: ManagedToolStore.ManagedToolProvenance | null) =>
  release === null ? null : { version: release.version, source: release.source };

/** Noli's rule: offer a newer release, or the same version when the installed one is damaged. */
function offered(status: ManagedToolStatus, release: ManagedToolRelease | null) {
  if (release === null) return null;
  if (status.active === null) return release;
  const order = compareSemverVersions(release.offer.version, status.active.version);
  return order > 0 || (order === 0 && status.installation === "damaged") ? release : null;
}

export const make = Effect.fn("ManagedTools.make")(function* (options: ManagedToolsOptions) {
  const store = yield* ManagedToolStore.ManagedToolStore;
  const gate = yield* ProviderInstallationGate.ProviderInstallationGate;
  const providers = yield* ProviderRegistry.ProviderRegistry;
  const settings = yield* ServerSettingsService;
  const platform = yield* HostProcess.Platform;
  const arch = yield* HostProcess.Architecture;
  const environment = yield* HostProcess.Environment;
  const scope = yield* Effect.scope;
  const host = { platform, arch };
  const offeredSources = options.sources.filter((source) => {
    const drivers = TOOL_DRIVERS[source.tool];
    return drivers.length === 0 || drivers.some(options.qualified);
  });
  const sources = new Map(offeredSources.map((source) => [source.tool, source]));
  // The checked release behind each published offer; plans stay on the server.
  const releases = new Map<ManagedToolKey, ManagedToolRelease>();
  const running = new Map<ManagedToolKey, Fiber.Fiber<unknown, unknown>>();
  // Tools with an admitted operation, from admission until it finishes.
  const busy = new Set<ManagedToolKey>();
  let sequence = 0;

  const initialSettings = yield* settings.getSettings.pipe(
    Effect.map((current) => current.managedToolChecks),
    Effect.orElseSucceed(() => true),
  );
  const state = yield* ManagedToolsStateRef;
  yield* SubscriptionRef.set(state, {
    automaticChecks: initialSettings,
    tools: offeredSources.map((source): ManagedToolStatus => ({
      tool: source.tool,
      label: source.label,
      supported: source.supports(host),
      installation: "missing",
      active: null,
      previous: null,
      offer: null,
      checking: false,
      checkedAt: null,
      checkError: null,
      operation: null,
    })),
  });

  const statusOf = (tool: ManagedToolKey) =>
    SubscriptionRef.get(state).pipe(
      Effect.map((current) => current.tools.find((entry) => entry.tool === tool) ?? null),
    );
  const updateTool = (
    tool: ManagedToolKey,
    change: (status: ManagedToolStatus) => ManagedToolStatus,
  ) =>
    SubscriptionRef.update(state, (current) => ({
      ...current,
      tools: current.tools.map((entry) => (entry.tool === tool ? change(entry) : entry)),
    }));
  const updateOperation = (
    tool: ManagedToolKey,
    change: (operation: ManagedToolOperation) => ManagedToolOperation,
  ) =>
    updateTool(tool, (status) =>
      status.operation === null ? status : { ...status, operation: change(status.operation) },
    );

  /** Reads the installed releases; a record that cannot be trusted is reported, not used. */
  const refreshInstalled = Effect.fn("ManagedTools.refreshInstalled")(function* (
    tool: ManagedToolKey,
  ) {
    const installed = yield* Effect.result(store.inspect(tool));
    yield* updateTool(tool, (status) => {
      if (installed._tag === "Failure") {
        return { ...status, checkError: truncate(installed.failure.message) };
      }
      const value = installed.success;
      return value._tag === "Missing"
        ? { ...status, installation: "missing", active: null, previous: null }
        : {
            ...status,
            installation: value._tag === "Ready" ? "ready" : "damaged",
            active: installedRelease(value.active),
            previous: installedRelease(value.previous),
          };
    });
    return installed._tag === "Success";
  });

  /** Read-only: the release this host would be offered now, or null. */
  const discover = Effect.fn("ManagedTools.discover")(function* (source: ManagedToolSource) {
    const feed = yield* Effect.try({
      try: () => configuredFeed(packageJson.version, environment),
      catch: (cause) => new ManagedToolSourceError({ tool: source.tool, reason: "feed", cause }),
    });
    const release = yield* source.check({
      feed,
      host,
      endpoints: options.endpoints,
      compatibility: options.compatibility,
    });
    const status = yield* statusOf(source.tool);
    return status === null ? null : offered(status, release);
  });

  const checkTool = Effect.fn("ManagedTools.checkTool")(function* (tool: ManagedToolKey) {
    const source = sources.get(tool);
    const status = yield* statusOf(tool);
    if (source === undefined || status === null || !status.supported || status.checking) return;
    yield* updateTool(tool, (current) => ({ ...current, checking: true }));
    // Malformed install records fail closed before any request, as in Noli.
    const trusted = yield* refreshInstalled(tool);
    const result = trusted ? yield* Effect.result(discover(source)) : null;
    const now = yield* Clock.currentTimeMillis;
    yield* Effect.sync(() => {
      if (result?._tag === "Success" && result.success !== null) {
        releases.set(tool, result.success);
      }
    });
    yield* updateTool(tool, (current) => {
      const base = { ...current, checking: false, checkedAt: now };
      if (result === null) return base;
      if (result._tag === "Failure") {
        const failure = result.failure;
        return {
          ...base,
          checkError: truncate(failure instanceof Error ? failure.message : "The check failed."),
        };
      }
      // An admitted install keeps the offer it was admitted for until its own recheck.
      if (current.operation?.state === "running") return { ...base, checkError: null };
      if (result.success === null) releases.delete(tool);
      return {
        ...base,
        checkError: null,
        offer:
          result.success === null
            ? null
            : { id: result.success.offer.id, version: result.success.offer.version },
      };
    });
  });

  const checkAll = Effect.forEach(offeredSources, (source) => checkTool(source.tool), {
    concurrency: "unbounded",
    discard: true,
  });

  const instancesOf = (tool: ManagedToolKey) =>
    providers.getProviders.pipe(
      Effect.map((list) =>
        list
          .filter((provider) => TOOL_DRIVERS[tool].includes(provider.driver))
          .map((provider): ProviderInstanceId => provider.instanceId),
      ),
    );

  /** Swaps only after every session that may run the tool has finished; new ones wait. */
  const drained =
    (tool: ManagedToolKey) =>
    <A, E>(swap: Effect.Effect<A, E>) =>
      Effect.gen(function* () {
        yield* updateOperation(tool, (operation) => ({ ...operation, phase: "waiting" }));
        const instances = yield* instancesOf(tool);
        return yield* instances.length === 0 ? swap : gate.update(instances, swap);
      });

  const finish = Effect.fn("ManagedTools.finish")(function* (
    tool: ManagedToolKey,
    operationId: string,
    exit: Exit.Exit<OperationOutcome, unknown>,
  ) {
    // A client that sees the outcome also sees the installed releases it produced, and may
    // start the next operation at once.
    yield* refreshInstalled(tool);
    // Drivers run `current`, so their status only needs a fresh probe, never a rebuild. Every
    // instance of the tool's drivers needs one: account instances are never the driver's default.
    if (Exit.isSuccess(exit) && exit.value.state === "succeeded") {
      yield* instancesOf(tool).pipe(
        Effect.flatMap((instances) =>
          Effect.forEach(instances, (instanceId) => providers.refreshInstance(instanceId), {
            discard: true,
          }),
        ),
        Effect.forkIn(scope),
      );
    }
    yield* Effect.sync(() => {
      running.delete(tool);
      busy.delete(tool);
    });
    const now = yield* Clock.currentTimeMillis;
    const squashed = Exit.isSuccess(exit) ? null : Cause.squash(exit.cause);
    const outcome: OperationOutcome = Exit.isSuccess(exit)
      ? exit.value
      : Cause.hasInterruptsOnly(exit.cause)
        ? { state: "cancelled", version: null, message: "Cancelled; the active release stays." }
        : {
            state: "failed",
            version: null,
            message: truncate(squashed instanceof Error ? squashed.message : "The update failed."),
          };
    yield* updateOperation(tool, (operation) =>
      operation.id !== operationId
        ? operation
        : {
            ...operation,
            state: outcome.state,
            phase: null,
            version: outcome.version,
            message: outcome.message,
            finishedAt: now,
          },
    );
  });

  const admit = Effect.fn("ManagedTools.admit")(function* (
    tool: ManagedToolKey,
    kind: ManagedToolOperation["kind"],
    offerId: string | null,
    operationId: string | undefined,
    validate: (status: ManagedToolStatus) => Effect.Effect<void, ManagedToolsError>,
  ) {
    const status = yield* statusOf(tool);
    if (status === null || !status.supported || !sources.has(tool)) {
      return yield* new ManagedToolsError({ tool, code: "unsupported" });
    }
    if (operationId !== undefined && status.operation?.id === operationId) {
      return { status, operation: status.operation, repeated: true };
    }
    yield* validate(status);
    // Checked and taken in one step, so two clicks cannot both start.
    const reserved = yield* Effect.sync(() => {
      if (busy.has(tool)) return false;
      busy.add(tool);
      return true;
    });
    if (!reserved) return yield* new ManagedToolsError({ tool, code: "busy" });
    const now = yield* Clock.currentTimeMillis;
    const operation: ManagedToolOperation = {
      id: operationId ?? `${now.toString(36)}-${++sequence}`,
      kind,
      offerId,
      state: "running",
      phase: kind === "install" ? "preparing" : null,
      version: null,
      message: null,
      startedAt: now,
      finishedAt: null,
    };
    return { status, operation, repeated: false };
  });

  // Publishing the operation and forking its work cannot be split by an interruption.
  const start = Effect.fn("ManagedTools.start")(function* <E>(
    tool: ManagedToolKey,
    operation: ManagedToolOperation,
    work: Effect.Effect<OperationOutcome, E>,
  ) {
    yield* updateTool(tool, (status) => ({ ...status, operation }));
    const fiber = yield* work.pipe(
      Effect.onExit((exit) => finish(tool, operation.id, exit)),
      Effect.forkIn(scope),
    );
    running.set(tool, fiber);
    return operation;
  }, Effect.uninterruptible);

  const install: ManagedTools["Service"]["install"] = Effect.fn("ManagedTools.install")(
    function* (input) {
      // Noli's order: a repeated click is answered first, then a stale offer is refused.
      const tool = input.tool;
      const admitted = yield* admit(tool, "install", input.offerId, input.operationId, (status) =>
        admitOffer(
          tool,
          status.offer === null ? null : { ...status.offer, tool },
          input.offerId,
        ).pipe(
          Effect.asVoid,
          Effect.catchTags({
            ManagedToolOfferStaleError: () =>
              Effect.fail(new ManagedToolsError({ tool, code: "offer_stale" })),
          }),
        ),
      );
      if (admitted.repeated) return admitted.operation;
      const source = sources.get(tool)!;
      const label = admitted.status.label;
      const onPhase = (phase: ManagedToolInstallPhase) =>
        updateOperation(tool, (operation) => ({ ...operation, phase }));
      const work = installOffer({
        expectedId: input.offerId,
        check: discover(source).pipe(
          Effect.map((release) => (release === null ? null : { offer: release.offer, release })),
        ),
        install: (release: ManagedToolRelease) =>
          store.install(release.plan, { onPhase, aroundSwap: drained(tool) }),
      }).pipe(
        Effect.flatMap((outcome) =>
          Effect.gen(function* () {
            if (outcome._tag === "Installed") {
              yield* Effect.sync(() => releases.delete(tool));
              yield* updateTool(tool, (status) => ({ ...status, offer: null }));
              return {
                state: "succeeded" as const,
                version: outcome.installed.version,
                message: null,
              };
            }
            // The recheck found another release, or none: publish it and install nothing.
            const next = outcome.offer;
            yield* updateTool(tool, (status) => ({
              ...status,
              offer: next === null ? null : { id: next.id, version: next.version },
            }));
            return {
              state: "stale" as const,
              version: null,
              message:
                next === null
                  ? `The ${label} release is no longer available to install. Check for updates again.`
                  : `A different ${label} release appeared. Review the new offer and try again.`,
            };
          }),
        ),
      );
      return yield* start(tool, admitted.operation, work);
    },
  );

  const rollback: ManagedTools["Service"]["rollback"] = Effect.fn("ManagedTools.rollback")(
    function* (tool) {
      const admitted = yield* admit(tool, "rollback", null, undefined, (status) =>
        status.previous === null
          ? Effect.fail(new ManagedToolsError({ tool, code: "no_rollback" }))
          : Effect.void,
      );
      const work = store.rollback(tool, { aroundSwap: drained(tool) }).pipe(
        Effect.map((target) => ({
          state: "succeeded" as const,
          version: target.version,
          message: null,
        })),
      );
      return yield* start(tool, admitted.operation, work);
    },
  );

  const cancel: ManagedTools["Service"]["cancel"] = Effect.fn("ManagedTools.cancel")(
    function* (tool) {
      const fiber = running.get(tool);
      if (fiber !== undefined) yield* Fiber.interrupt(fiber);
    },
  );

  const check: ManagedTools["Service"]["check"] = Effect.fn("ManagedTools.check")(function* (tool) {
    yield* (tool === undefined ? checkAll : checkTool(tool)).pipe(Effect.forkIn(scope));
    return yield* SubscriptionRef.get(state);
  });

  // Installed state is read in the background: hashing a large executable is slow. `current`
  // is realigned first, in case a crash fell between the record and the link.
  yield* Effect.forEach(
    offeredSources,
    (source) =>
      store
        .syncCurrent(source.tool)
        .pipe(Effect.ignore({ log: true }), Effect.andThen(refreshInstalled(source.tool))),
    { discard: true },
  ).pipe(Effect.forkIn(scope));

  yield* settings.streamChanges.pipe(
    Stream.runForEach((current) =>
      SubscriptionRef.update(state, (value) =>
        value.automaticChecks === current.managedToolChecks
          ? value
          : { ...value, automaticChecks: current.managedToolChecks },
      ),
    ),
    Effect.forkIn(scope),
  );

  // Read-only checks; with them off, nothing here reaches the network.
  yield* Effect.gen(function* () {
    yield* Effect.sleep(Duration.millis(yield* Random.nextIntBetween(0, FIRST_CHECK_MAX_DELAY_MS)));
    for (;;) {
      if ((yield* SubscriptionRef.get(state)).automaticChecks) yield* checkAll;
      const jitter = yield* Random.nextIntBetween(0, CHECK_JITTER_MS);
      yield* Effect.sleep(Duration.sum(CHECK_INTERVAL, Duration.millis(jitter)));
    }
  }).pipe(Effect.forkIn(scope));

  return ManagedTools.of({
    state: SubscriptionRef.changes(state),
    snapshot: SubscriptionRef.get(state),
    check,
    install,
    rollback,
    cancel,
  });
});

export const DEFAULT_MANAGED_TOOLS_OPTIONS: ManagedToolsOptions = {
  sources: [
    claudeCodeSource,
    codexSource,
    antigravitySource,
    ghSource,
    glabSource,
    opencodeSource,
    ...profileCliSources,
  ],
  endpoints: DEFAULT_ENDPOINTS,
  compatibility: BUNDLED_TOOL_COMPATIBILITY,
  qualified: isQualifiedDriver,
};

/** The store and the shared state: provided below the provider drivers, which lease from them. */
export const layerShared = Layer.mergeAll(ManagedToolStore.layer, layerStateRef);

export const layer = Layer.effect(ManagedTools, make(DEFAULT_MANAGED_TOOLS_OPTIONS));
