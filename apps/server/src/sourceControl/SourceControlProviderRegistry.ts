// oxlint-disable-next-line effecttsgo/node-builtin-import -- A synchronous digest binds the publish confirmation to one checkout and server lifetime.
import * as NodeCrypto from "node:crypto";
import { isSshRemoteUrl } from "@noli/shared/sourceControl";
import { parseGitRemoteHost } from "@noli/source-control-core/shared/definition";
import { repositoryOwner } from "./profileEnvironment.ts";
import { forgejoDefaultKey, type ProjectId, SourceControlProviderKind } from "@noli/contracts";
import * as Cache from "effect/Cache";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import * as Exit from "effect/Exit";
import * as Hash from "effect/Hash";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Result from "effect/Result";
import * as Stream from "effect/Stream";
import {
  SourceControlProviderError,
  SourceControlRepositoryError,
  type SourceControlProviderDiscoveryItem,
  type SourceControlProviderAuth,
} from "@noli/contracts";

import * as BuiltInDrivers from "./builtInDrivers.ts";
import { sourceControlDefinitions } from "./sourceControlDefinitions.ts";
import * as SourceControlProvider from "@noli/source-control-core/server/SourceControlProvider";
import {
  probeSourceControlProvider,
  refineUnknownRemoteProvider,
  type SourceControlProviderDiscoverySpec,
  type PublishCredential,
  type UnknownRemoteVerdict,
} from "@noli/source-control-core/server/discovery";
import * as SourceControlHost from "@noli/source-control-core/server/SourceControlHost";

import * as ServerConfig from "../config.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as VcsDriverRegistry from "../vcs/VcsDriverRegistry.ts";

export const publishCheckout = Context.Reference<string | true | undefined>(
  "noli/sourceControl/publishCheckout",
  { defaultValue: () => undefined },
);

const PROVIDER_DETECTION_CACHE_CAPACITY = 2_048;
const PROVIDER_DETECTION_CACHE_TTL = Duration.seconds(5);
const UNKNOWN_REMOTE_CACHE_CAPACITY = 512;
const UNKNOWN_REMOTE_CACHE_TTL = Duration.hours(1);

export interface SourceControlProviderRegistration {
  readonly kind: SourceControlProviderKind;
  readonly provider: SourceControlProvider.SourceControlProvider["Service"];
  readonly discovery: SourceControlProviderDiscoverySpec;
}

export interface SourceControlProviderHandle {
  readonly provider: SourceControlProvider.SourceControlProvider["Service"];
  readonly context: SourceControlProvider.SourceControlProviderContext | null;
}

export class SourceControlProviderRegistry extends Context.Service<
  SourceControlProviderRegistry,
  {
    readonly resolveLink: (
      input: Parameters<SourceControlProvider.ResolveSourceControlLink>[0],
    ) => Effect.Effect<ReturnType<SourceControlProvider.ResolveSourceControlLink>>;
    readonly get: (
      kind: SourceControlProviderKind,
    ) => Effect.Effect<
      SourceControlProvider.SourceControlProvider["Service"],
      SourceControlProviderError
    >;
    readonly resolveHandle: (input: {
      readonly cwd: string;
      readonly context?: SourceControlProvider.SourceControlProviderContext;
    }) => Effect.Effect<SourceControlProviderHandle, SourceControlProviderError>;
    readonly resolve: (input: {
      readonly cwd: string;
    }) => Effect.Effect<
      SourceControlProvider.SourceControlProvider["Service"],
      SourceControlProviderError
    >;
    readonly publishSelection?: (
      kind: string,
      cwd: string | true,
      newProjectId?: string,
      confirmation?: { host: string | undefined },
    ) => Effect.Effect<
      {
        revision: number;
        stamp: string;
        project?: ProjectId | undefined;
        withCredential?: PublishCredential | undefined;
      } | null,
      SourceControlRepositoryError
    >;
    readonly discover: Effect.Effect<ReadonlyArray<SourceControlProviderDiscoveryItem>>;
  }
>()("noli/sourceControl/SourceControlProviderRegistry") {}

/** Puts a host's destinations first: the dialog suggests the first ready one, the user confirms. */
const suggestHost =
  (host: string | null) => (items: ReadonlyArray<SourceControlProviderDiscoveryItem>) => {
    if (host === null) return items;
    const suggested = host.toLowerCase();
    const matches = (item: SourceControlProviderDiscoveryItem) =>
      Number(Option.exists(item.auth.host, (named) => named.toLowerCase() === suggested));
    return items.toSorted((a, b) => matches(b) - matches(a));
  };

function unsupportedProvider(
  kind: SourceControlProviderKind,
): SourceControlProvider.SourceControlProvider["Service"] {
  // Binding context does not create a second provider-operation span.
  return SourceControlProvider.SourceControlProvider.of({
    kind,
    // Unknown hosts, and hosts whose forge a feature flag leaves out, have no readable change
    // requests; return none to avoid poll warnings on every refresh.
    listChangeRequests: Effect.fn("SourceControlProviderRegistry.unsupported.listChangeRequests")(
      () => Effect.succeed([]),
    ),
    getChangeRequest: (input) =>
      new SourceControlProviderError({
        provider: kind,
        operation: "getChangeRequest",
        cwd: input.cwd,
        reference: SourceControlProvider.transportSafeSourceControlErrorValue(input.reference),
        detail: `No ${kind} source control provider is registered.`,
      }),
    createChangeRequest: (input) =>
      new SourceControlProviderError({
        provider: kind,
        operation: "createChangeRequest",
        cwd: input.cwd,
        reference: SourceControlProvider.transportSafeSourceControlErrorValue(input.headSelector),
        detail: `No ${kind} source control provider is registered.`,
      }),
    getRepositoryCloneUrls: (input) =>
      new SourceControlProviderError({
        provider: kind,
        operation: "getRepositoryCloneUrls",
        cwd: input.cwd,
        repository: SourceControlProvider.transportSafeSourceControlErrorValue(input.repository),
        detail: `No ${kind} source control provider is registered.`,
      }),
    createRepository: (input) =>
      new SourceControlProviderError({
        provider: kind,
        operation: "createRepository",
        cwd: input.cwd,
        repository: SourceControlProvider.transportSafeSourceControlErrorValue(input.repository),
        detail: `No ${kind} source control provider is registered.`,
      }),
    getDefaultBranch: (input) =>
      new SourceControlProviderError({
        provider: kind,
        operation: "getDefaultBranch",
        cwd: input.cwd,
        detail: `No ${kind} source control provider is registered.`,
      }),
    checkoutChangeRequest: (input) =>
      new SourceControlProviderError({
        provider: kind,
        operation: "checkoutChangeRequest",
        cwd: input.cwd,
        reference: SourceControlProvider.transportSafeSourceControlErrorValue(input.reference),
        detail: `No ${kind} source control provider is registered.`,
      }),
  });
}

function selectProviderContext(
  remotes: ReadonlyArray<{
    readonly name: string;
    readonly url: string;
  }>,
): SourceControlProvider.SourceControlProviderContext | null {
  const candidates: Array<SourceControlProvider.SourceControlProviderContext> = [];
  for (const remote of remotes) {
    const provider = sourceControlDefinitions.recognizeRemote(remote.url);
    if (provider) {
      candidates.push({
        provider,
        remoteName: remote.name,
        remoteUrl: remote.url,
      });
    }
  }

  return (
    candidates.find((candidate) => candidate.remoteName === "origin") ??
    candidates.find((candidate) => candidate.provider.kind !== "unknown") ??
    candidates[0] ??
    null
  );
}

// A host asks to place a remote it claimed (Forgejo's login lookup), so only it is consulted.
function claimingKind(remoteUrl: string): SourceControlProviderKind | undefined {
  const kind = sourceControlDefinitions.recognizeRemote(remoteUrl)?.kind;
  return kind === "unknown" ? undefined : kind;
}

// Unknown hosts may be claimed by GitHub, GitLab or Forgejo using different checkout identities.
class UnknownRemoteLookup {
  readonly key: string;
  readonly lookup: Effect.Effect<UnknownRemoteVerdict>;

  constructor(
    context: SourceControlProvider.SourceControlProviderContext,
    identity: string,
    lookup: Effect.Effect<UnknownRemoteVerdict>,
  ) {
    this.lookup = lookup;
    this.key = [
      identity,
      context.provider.name,
      context.provider.baseUrl,
      context.remoteUrl.trim().replace(/(?<!\/\/[^/]*)[^/:]+\/[^/:]+\/?$/u, ""),
      context.requestedHost ?? "",
    ].join("\n");
  }

  [Equal.symbol](that: unknown): boolean {
    return that instanceof UnknownRemoteLookup && that.key === this.key;
  }
  [Hash.symbol](): number {
    return Hash.string(this.key);
  }
}

function discoveryFingerprint(items: ReadonlyArray<SourceControlProviderDiscoveryItem>): string {
  return JSON.stringify(
    items.map((item) => [
      item.kind,
      item.status,
      item.auth.status,
      Option.getOrNull(item.auth.host),
      item.auth.accounts?.map((account) => [account.host, account.authenticated]) ?? null,
      item.clients?.map((c) => [
        c.executable,
        c.status,
        c.auth.status,
        Option.getOrNull(c.auth.host),
        c.auth.accounts?.map((account) => [account.host, account.authenticated]),
      ]),
    ]),
  );
}

function bindProviderContext(
  provider: SourceControlProvider.SourceControlProvider["Service"],
  context: SourceControlProvider.SourceControlProviderContext | null,
): SourceControlProvider.SourceControlProvider["Service"] {
  if (context === null) {
    return provider;
  }

  return SourceControlProvider.SourceControlProvider.of({
    ...provider,
    listChangeRequests: Effect.fnUntraced(function* (input) {
      return yield* provider.listChangeRequests({
        ...input,
        context: input.context ?? context,
      });
    }),
    getChangeRequest: Effect.fnUntraced(function* (input) {
      return yield* provider.getChangeRequest({
        ...input,
        context: input.context ?? context,
      });
    }),
    createChangeRequest: Effect.fnUntraced(function* (input) {
      return yield* provider.createChangeRequest({
        ...input,
        context: input.context ?? context,
      });
    }),
    ...(provider.privateChangeRequestRemote === undefined
      ? {}
      : {
          privateChangeRequestRemote: (input) =>
            provider.privateChangeRequestRemote!({
              ...input,
              context: input.context ?? context,
            }),
        }),
    getRepositoryCloneUrls: Effect.fnUntraced(function* (input) {
      return yield* provider.getRepositoryCloneUrls({
        ...input,
        context: input.context ?? context,
      });
    }),
    createRepository: Effect.fnUntraced(function* (input) {
      return yield* provider.createRepository(input);
    }),
    getDefaultBranch: Effect.fnUntraced(function* (input) {
      return yield* provider.getDefaultBranch({
        ...input,
        context: input.context ?? context,
      });
    }),
    checkoutChangeRequest: Effect.fnUntraced(function* (input) {
      return yield* provider.checkoutChangeRequest({
        ...input,
        context: input.context ?? context,
      });
    }),
  });
}

function namedStamp(stamp: string, host: string, auth: SourceControlProviderAuth) {
  const login = Option.getOrUndefined(auth.account);
  if (
    auth.status !== "authenticated" ||
    !login ||
    Option.getOrUndefined(auth.host)?.toLowerCase() !== host.toLowerCase()
  )
    return null;
  return NodeCrypto.createHash("sha256")
    .update(JSON.stringify([stamp, host, login]))
    .digest("hex");
}

const makeRegistry = Effect.fn("makeSourceControlProviderRegistry")(function* (input: {
  readonly get: (
    kind: SourceControlProviderKind,
  ) => Effect.Effect<SourceControlProvider.SourceControlProvider["Service"] | null>;
  /** One host's spec when `kind` is given, else every host's. */
  readonly discoverySpecs: (
    kind?: SourceControlProviderKind,
  ) => Effect.Effect<ReadonlyArray<SourceControlProviderDiscoverySpec>>;
}) {
  const config = yield* ServerConfig.ServerConfig;
  const serverSettings = yield* ServerSettings.ServerSettingsService;
  const { process, resolveCheckout, credentialEpoch, projectOf, remoteProject } =
    yield* SourceControlHost.SourceControlHost;
  const instance = NodeCrypto.randomUUID();
  // Use the same checkout scope for the initial account display and the final check.
  const forPublish = <A, E, R>(
    kind: string,
    cwd: string,
    probe: Effect.Effect<A, E, R>,
    host?: string,
  ) =>
    resolveCheckout
      ? Effect.provideServiceEffect(
          probe,
          SourceControlHost.checkoutProfile,
          resolveCheckout(kind, { cwd, purpose: "publish", host }),
        )
      : probe;
  const publishSelection = Effect.fnUntraced(function* (
    kind: string,
    cwd: string | true,
    newProjectId?: string,
    confirmation?: { host: string | undefined },
  ) {
    const project = cwd === true || !projectOf ? undefined : yield* projectOf(cwd);
    if (project === null)
      return yield* new SourceControlRepositoryError({
        provider: SourceControlProviderKind.make(kind),
        operation: "publishRepository",
        detail:
          "Could not identify the project that owns this checkout. Check the project root and tracked folders.",
      });
    if (newProjectId !== undefined && project !== newProjectId) return null;
    const revision = credentialEpoch?.(kind) ?? 0;
    const target =
      cwd === true || newProjectId !== undefined ? "new" : [cwd.length, cwd, project].join(":");
    const stamp = NodeCrypto.createHash("sha256")
      .update([instance, kind, revision, target].join(":"))
      .digest("hex");
    if (!confirmation) return { project, revision, stamp };
    const spec = (yield* input.discoverySpecs(SourceControlProviderKind.make(kind))).find(
      (s) => s.kind === kind,
    );
    if (!spec) return null;
    if (spec.type === "api") return { project, revision, stamp };
    if (cwd === true) return null;
    const requested = confirmation.host;
    const named = spec.type === "managed-cli" ? spec.probeHost : undefined;
    if (named && !requested) return null;
    // External CLIs can switch accounts without a Noli settings change.
    const probe: Effect.Effect<{
      auth: SourceControlProviderAuth;
      withCredential?: PublishCredential;
    }> =
      named && requested
        ? named(cwd, requested)
        : probeSourceControlProvider({ cwd, process, spec });
    const session = NodeCrypto.randomUUID();
    const { auth, withCredential } = yield* forPublish(kind, cwd, probe, requested).pipe(
      Effect.provideService(repositoryOwner, { id: project }),
      Effect.provideService(SourceControlHost.publishSession, session),
    );
    const createWithSession: PublishCredential = (operation) =>
      Effect.provideService(operation, SourceControlHost.publishSession, session);
    const host = requested ?? Option.getOrUndefined(auth.host);
    const checked = host && namedStamp(stamp, host, auth);
    return checked && (credentialEpoch?.(kind) ?? 0) === revision
      ? { project, revision, stamp: checked, withCredential: withCredential ?? createWithSession }
      : null;
  });
  const vcsRegistry = yield* VcsDriverRegistry.VcsDriverRegistry;
  const get: SourceControlProviderRegistry["Service"]["get"] = (kind) =>
    input.get(kind).pipe(Effect.map((provider) => provider ?? unsupportedProvider(kind)));

  const unknownRemoteCache = yield* Cache.makeWith(
    (request: UnknownRemoteLookup) => request.lookup,
    {
      capacity: UNKNOWN_REMOTE_CACHE_CAPACITY,
      timeToLive: (exit) =>
        Exit.isSuccess(exit) && exit.value.settled ? UNKNOWN_REMOTE_CACHE_TTL : Duration.zero,
    },
  );
  const settingsChanges = yield* serverSettings.subscribeChanges;
  yield* Stream.runForEach(settingsChanges, () => Cache.invalidateAll(unknownRemoteCache)).pipe(
    Effect.forkScoped,
  );

  let lastDiscovery: string | undefined;

  const refineContext = (
    cwd: string,
    context: SourceControlProvider.SourceControlProviderContext | null,
  ): Effect.Effect<SourceControlProvider.SourceControlProviderContext | null> =>
    context === null || context.provider.kind !== "unknown"
      ? Effect.succeed(context)
      : Effect.flatMap(
          Effect.all([
            remoteProject?.(cwd) ?? Effect.undefined,
            resolveCheckout?.("forgejo", {
              cwd,
              host: parseGitRemoteHost(context.remoteUrl)?.host,
              purpose: isSshRemoteUrl(context.remoteUrl) ? "ssh" : undefined,
            }) ?? Effect.undefined,
          ]),
          ([project, profile]) =>
            Cache.get(
              unknownRemoteCache,
              new UnknownRemoteLookup(
                context,
                [
                  project === null ? cwd : project,
                  profile?.id === undefined ? "machine" : (profile.id ?? cwd),
                  credentialEpoch?.("forgejo"),
                  credentialEpoch?.("github"),
                  credentialEpoch?.("gitlab"),
                ].join("\n"),
                input
                  .discoverySpecs(claimingKind(context.remoteUrl))
                  .pipe(
                    Effect.flatMap((specs) =>
                      refineUnknownRemoteProvider({ specs, process, cwd, context }).pipe(
                        Effect.provideService(SourceControlHost.checkoutProfile, profile ?? null),
                      ),
                    ),
                  ),
              ),
            ),
        ).pipe(Effect.map(({ provider }) => (provider ? { ...context, provider } : context)));

  /** The hosts a checkout fetches from and pushes to, with null for one that cannot be read. */
  const checkoutRemoteHosts = Effect.fn("SourceControlProviderRegistry.checkoutRemoteHosts")(
    function* (cwd: string) {
      // Read directly: a driver's remote keeps only one of several push addresses.
      const { stdout } = yield* process.run({
        operation: "source-control.discovery.publish-remotes",
        command: "git",
        args: ["remote", "-v"],
        cwd,
        timeoutMs: 5000,
        maxOutputBytes: 64_000,
      });
      const lines = stdout.split(/\r?\n/).filter((line) => line.trim());
      return new Set(
        lines.map((line) => {
          const url = line.split(/\s+/)[1] ?? "";
          const known = sourceControlDefinitions.recognizeRemote(url);
          return parseGitRemoteHost(known?.baseUrl ?? url)?.host ?? null;
        }),
      );
    },
    Effect.orElseSucceed(() => new Set([null])),
  );

  const detectProviderContext = Effect.fn("SourceControlProviderRegistry.detectProviderContext")(
    (cwd: string) =>
      vcsRegistry.resolve({ cwd }).pipe(
        Effect.flatMap((handle) => handle.driver.listRemotes(cwd)),
        Effect.map((remotes) => selectProviderContext(remotes.remotes)),
        Effect.mapError(
          (error) =>
            new SourceControlProviderError({
              provider: SourceControlProviderKind.make("unknown"),
              operation: "detectProvider",
              cwd,
              detail: "Failed to detect source control provider.",
              cause: error,
            }),
        ),
      ),
  );

  const providerContextCache = yield* Cache.makeWith<
    string,
    SourceControlProvider.SourceControlProviderContext | null,
    SourceControlProviderError
  >(detectProviderContext, {
    capacity: PROVIDER_DETECTION_CACHE_CAPACITY,
    timeToLive: (exit) => (Exit.isSuccess(exit) ? PROVIDER_DETECTION_CACHE_TTL : Duration.zero),
  });

  const resolveHandle: SourceControlProviderRegistry["Service"]["resolveHandle"] = (input) =>
    (input.context === undefined
      ? Cache.get(providerContextCache, input.cwd)
      : Effect.succeed(input.context)
    ).pipe(
      Effect.flatMap((context) => refineContext(input.cwd, context)),
      Effect.flatMap((context) => {
        const kind = context?.provider.kind ?? SourceControlProviderKind.make("unknown");
        return get(kind).pipe(
          Effect.map(
            (provider) =>
              ({
                provider: bindProviderContext(provider, context),
                context,
              }) satisfies SourceControlProviderHandle,
          ),
        );
      }),
    );

  return SourceControlProviderRegistry.of({
    resolveLink: Effect.fn("SourceControlProviderRegistry.resolveLink")((link) => {
      if (link.url.protocol !== "https:" || link.url.username || link.url.password) {
        return Effect.undefined;
      }
      const kind = sourceControlDefinitions.recognizeRemote(link.url.href)?.kind;
      return kind
        ? input.get(kind).pipe(Effect.map((provider) => provider?.resolveLink?.(link)))
        : Effect.undefined;
    }),
    get,
    resolveHandle,
    resolve: Effect.fn("SourceControlProviderRegistry.resolve")(function (input) {
      return resolveHandle(input).pipe(Effect.map((handle) => handle.provider));
    }),
    publishSelection,
    discover: Effect.flatMap(
      Effect.gen(function* () {
        const checkout = yield* publishCheckout;
        return [
          yield* SourceControlHost.checkoutProfile,
          checkout,
          typeof checkout === "string" ? yield* checkoutRemoteHosts(checkout) : null,
        ] as const;
      }),
      ([profile, checkout, remoteHosts]) =>
        input.discoverySpecs().pipe(
          Effect.flatMap((discoverySpecs) =>
            Effect.forEach(
              profile
                ? discoverySpecs.filter((spec) => spec.kind === profile.kind)
                : discoverySpecs,
              Effect.fnUntraced(function* (spec: SourceControlProviderDiscoverySpec) {
                const resolved = checkout
                  ? yield* Effect.result(publishSelection(spec.kind, checkout))
                  : undefined;
                if (resolved && Result.isFailure(resolved))
                  return [
                    {
                      kind: spec.kind,
                      label: spec.label,
                      installHint: spec.installHint,
                      status: "available" as const,
                      version: Option.none<string>(),
                      detail: Option.none<string>(),
                      auth: {
                        status: "unknown" as const,
                        account: Option.none<string>(),
                        host: Option.none<string>(),
                        detail: Option.some(resolved.failure.detail),
                      },
                    },
                  ];
                const selection = resolved?.success;
                const cwd = typeof checkout === "string" ? checkout : config.cwd;
                const probeDestination = (authority?: string, machine = false) => {
                  const probe = probeSourceControlProvider({
                    spec,
                    process,
                    cwd,
                  }).pipe(
                    Effect.flatMap((item) => {
                      if (!selection) return Effect.succeed(item);
                      if (spec.type === "api")
                        return Effect.succeed({ ...item, publishRevision: selection.stamp });
                      const host = Option.getOrUndefined(item.auth.host);
                      if (!host || item.auth.status !== "authenticated")
                        return Effect.succeed(item);
                      const verify: Effect.Effect<{ auth: SourceControlProviderAuth }> =
                        spec.type === "managed-cli" && spec.probeHost
                          ? spec.probeHost(cwd, host)
                          : Effect.succeed(item);
                      return Effect.map(verify, ({ auth }) => {
                        const stamp = namedStamp(selection.stamp, authority ?? host, auth);
                        return stamp
                          ? { ...item, auth, publishRevision: stamp }
                          : { ...item, auth };
                      });
                    }),
                  );
                  // Settings lists the machine's fj and gt installations independently of its host defaults.
                  const scoped =
                    !profile && (machine || !checkout) && spec.kind === "forgejo"
                      ? Effect.provideService(probe, SourceControlHost.checkoutProfile, {
                          kind: spec.kind,
                          id: undefined,
                          revision: credentialEpoch?.(spec.kind) ?? 0,
                        })
                      : checkout
                        ? Effect.provideService(
                            forPublish(spec.kind, cwd, probe, authority),
                            SourceControlHost.publishSession,
                            NodeCrypto.randomUUID(),
                          )
                        : probe;
                  // A startup directory is not a checkout selected by the user.
                  return Effect.provideService(scoped, repositoryOwner, {
                    id: selection?.project,
                  });
                };
                if (spec.kind === "forgejo" && selection) {
                  const settings = yield* serverSettings.credentialSettings.pipe(
                    Effect.orElseSucceed(() => null),
                  );
                  const pins = settings?.sourceControlProfileIds;
                  if (pins && !(selection.project && pins["forgejo:" + selection.project])) {
                    const servers = Object.keys(pins)
                      .filter((key) => key.startsWith("forgejo@"))
                      .map((key) => key.slice("forgejo@".length));
                    if (servers.length) {
                      // A machine login is eligible only on an authority without a default.
                      const rows = yield* Effect.forEach(
                        [...servers, undefined],
                        (host) => probeDestination(host, host === undefined),
                        { concurrency: 2 },
                      );
                      const machine = rows.at(-1)!;
                      const host = Option.getOrUndefined(machine.auth.host);
                      if (!machine.publishRevision || !host || pins[forgejoDefaultKey(host)])
                        rows.pop();
                      return rows;
                    }
                  }
                }
                const primary = yield* probeDestination();
                if (
                  selection &&
                  spec.type === "managed-cli" &&
                  spec.publishHosts &&
                  spec.probeHost &&
                  primary.status === "available"
                ) {
                  const owner = { id: selection.project };
                  const hosts = new Set(
                    yield* Effect.provideService(spec.publishHosts(cwd), repositoryOwner, owner),
                  );
                  if (primary.publishRevision) hosts.delete(Option.getOrThrow(primary.auth.host));
                  const probeHost = spec.probeHost;
                  const additional = yield* Effect.forEach(
                    hosts,
                    (host) =>
                      forPublish(spec.kind, cwd, probeHost(cwd, host), host).pipe(
                        Effect.provideService(repositoryOwner, owner),
                        Effect.map(({ auth }) => {
                          const publishRevision = namedStamp(selection.stamp, host, auth);
                          return publishRevision ? [{ ...primary, auth, publishRevision }] : [];
                        }),
                      ),
                    { concurrency: 2 },
                  );
                  const ready = additional.flat();
                  if (ready.length) {
                    const rows = primary.publishRevision ? [primary, ...ready] : ready;
                    if (rows.length === 1 || !spec.defaultPublishHost || remoteHosts?.size !== 0)
                      return rows;
                    return yield* forPublish(spec.kind, cwd, spec.defaultPublishHost(cwd)).pipe(
                      Effect.provideService(repositoryOwner, owner),
                      Effect.map((host) => suggestHost(host)(rows)),
                    );
                  }
                }
                return [primary];
              }),
              { concurrency: "unbounded" },
            ),
          ),
          Effect.map((groups) =>
            groups.flatMap(suggestHost(remoteHosts?.size === 1 ? [...remoteHosts][0]! : null)),
          ),
          // A CLI installed or signed in since the last check may claim a remote no forge claimed.
          Effect.tap((items) => {
            if (profile || checkout) return Effect.void;
            const fingerprint = discoveryFingerprint(items);
            if (fingerprint === lastDiscovery) return Effect.void;
            const changed = lastDiscovery !== undefined;
            lastDiscovery = fingerprint;
            return changed ? Cache.invalidateAll(unknownRemoteCache) : Effect.void;
          }),
        ),
    ),
  });
});

/** @public */
export const makeWithProviders = Effect.fn("makeSourceControlProviderRegistryWithProviders")(
  function (registrations: ReadonlyArray<SourceControlProviderRegistration>) {
    const providers = new Map(
      registrations.map((registration) => [registration.kind, registration.provider]),
    );
    return makeRegistry({
      get: (kind) => Effect.succeed(providers.get(kind) ?? null),
      discoverySpecs: (kind) =>
        Effect.succeed(
          registrations.flatMap((registration) =>
            kind === undefined || registration.kind === kind ? [registration.discovery] : [],
          ),
        ),
    });
  },
);

const make = Effect.gen(function* () {
  const drivers = yield* BuiltInDrivers.SourceControlDrivers;
  return yield* makeRegistry({
    get: (kind) =>
      drivers.get(kind).pipe(Effect.map((instance) => instance?.sourceControl ?? null)),
    discoverySpecs: (kind) =>
      Effect.forEach(kind === undefined ? drivers.kinds : [kind], (kind) => drivers.get(kind)).pipe(
        Effect.map((instances) => instances.flatMap((instance) => instance?.discovery ?? [])),
      ),
  });
});

export const layer = Layer.effect(SourceControlProviderRegistry, make);
