import {
  BearerConnectionCredential,
  BearerConnectionProfile,
  BearerConnectionRegistration,
  BearerConnectionTarget,
  mapRemoteEnvironmentError,
  meshConnectionId,
  meshUpdateRequiredError,
} from "@noli/client-runtime/connection";
import { fetchRemoteEnvironmentDescriptor } from "@noli/client-runtime/environment";
import { type MeshPairedServer, type MeshStatus, meshServerReach } from "@noli/contracts";
import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Ref from "effect/Ref";
import { FetchHttpClient } from "effect/http";

import * as MeshApi from "./api";

/**
 * A paired server that shares no protocol version with this build answers with no session; it
 * is still registered, paused with the same version skew a descriptor mismatch shows, so its
 * remote update stays one click away.
 */
const loadMeshConnectionRegistration = Effect.fn("web.meshRoutes.loadRegistration")(function* (
  server: MeshPairedServer,
  cached: BearerConnectionRegistration | undefined,
) {
  const route = yield* MeshApi.openRoute(server.instanceId);
  const descriptor = yield* fetchRemoteEnvironmentDescriptor({
    httpBaseUrl: route.httpBaseUrl,
  }).pipe(Effect.mapError(mapRemoteEnvironmentError));
  const connectionId = meshConnectionId(server.instanceId);
  const label = descriptor.label || server.name;
  const session = route.session;
  const refusal =
    session._tag === "granted"
      ? undefined
      : meshUpdateRequiredError({
          code: session.code,
          serverLabel: label,
          serverVersion: session.serverVersion || descriptor.serverVersion,
        });
  return new BearerConnectionRegistration({
    target: new BearerConnectionTarget({
      environmentId: descriptor.environmentId,
      label,
      connectionId,
    }),
    profile: new BearerConnectionProfile({
      connectionId,
      environmentId: descriptor.environmentId,
      label,
      httpBaseUrl: route.httpBaseUrl,
      wsBaseUrl: route.wsBaseUrl,
    }),
    // A refused route carries no session; a paused entry never uses its credential.
    credential:
      session._tag === "granted"
        ? new BearerConnectionCredential({ token: session.bearerToken })
        : (cached?.credential ?? new BearerConnectionCredential({ token: "" })),
    ...(refusal === undefined
      ? {}
      : {
          unsupported: {
            reason: refusal.message,
            ...(refusal.versionSkew === undefined ? {} : { versionSkew: refusal.versionSkew }),
          },
        }),
  });
});

// A restart on either side changes the route: here the local port, there the session (a paired
// server issues a new one when it restarts, and that revokes the old). Reopening picks both up.
// The status long poll answers at least every 25 s, so a due route is reopened then.
const MESH_ROUTE_REFRESH_MS = 20_000;
// How soon to ask again when this machine's own server did not answer.
const MESH_STATUS_RETRY = "3 seconds";

interface MeshRouteEntry {
  readonly registration: BearerConnectionRegistration;
  readonly refreshAtEpochMs: number;
}

/**
 * Paired servers stay registered while they are unreachable, so they show as offline rather
 * than vanish. Only forgetting the pairing removes one.
 */
const refreshMeshRoutes = Effect.fn("web.meshRoutes.refresh")(function* (
  routes: Ref.Ref<ReadonlyMap<string, MeshRouteEntry>>,
  status: MeshStatus,
) {
  // A helper that is restarting lists no servers; that is not the pairings being forgotten.
  if (!status.available) return;
  const previous = yield* Ref.get(routes);
  const nowEpochMs = yield* Clock.currentTimeMillis;
  const entries = yield* Effect.forEach(
    status.servers,
    (server) => {
      const cached = previous.get(server.instanceId);
      if (cached !== undefined && nowEpochMs < cached.refreshAtEpochMs) {
        return Effect.succeed([server.instanceId, cached] as const);
      }
      // The helper already knows the dial would fail; ask again once discovery finds it.
      const reach = meshServerReach(status, server.instanceId);
      if (reach === "offline" || reach === "helper_offline") {
        return Effect.succeed(
          cached === undefined ? undefined : ([server.instanceId, cached] as const),
        );
      }
      return loadMeshConnectionRegistration(server, cached?.registration).pipe(
        Effect.option,
        Effect.map((built) => {
          const registration = Option.getOrUndefined(built) ?? cached?.registration;
          return registration === undefined
            ? undefined
            : ([
                server.instanceId,
                { registration, refreshAtEpochMs: nowEpochMs + MESH_ROUTE_REFRESH_MS },
              ] as const);
        }),
      );
    },
    { concurrency: "unbounded" },
  );
  yield* Ref.set(routes, new Map(entries.filter((entry) => entry !== undefined)));
});

/**
 * Follows this machine's Mesh status by long poll and keeps a route to each paired server, for
 * as long as the calling scope lives. Answers the registrations to show now. Dialling a paired
 * server can take seconds, so it runs beside the caller and never delays it.
 */
export const followMeshRoutes = Effect.gen(function* () {
  const routes = yield* Ref.make<ReadonlyMap<string, MeshRouteEntry>>(new Map());
  yield* Effect.gen(function* () {
    let afterSeq = -1;
    while (true) {
      const update = yield* MeshApi.waitStatus(afterSeq).pipe(Effect.option);
      if (Option.isNone(update)) {
        // This machine's server may have restarted with new forward ports: reopen every route.
        yield* Ref.update(
          routes,
          (current) =>
            new Map([...current].map(([id, entry]) => [id, { ...entry, refreshAtEpochMs: 0 }])),
        );
        afterSeq = -1;
        yield* Effect.sleep(MESH_STATUS_RETRY);
        continue;
      }
      afterSeq = update.value.seq;
      yield* refreshMeshRoutes(routes, update.value.status);
    }
  }).pipe(Effect.provide(FetchHttpClient.layer), Effect.forkScoped);
  return Ref.get(routes).pipe(
    Effect.map((current) => [...current.values()].map((entry) => entry.registration)),
  );
});
