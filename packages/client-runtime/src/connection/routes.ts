import {
  isLocalLoopbackHost,
  isPrivateNetworkHost,
  isSharedAddressSpaceHost,
  isTailnetHost,
} from "@noli/shared/hostClassification";
import * as Option from "effect/Option";
import { mFallback, msg, type M } from "gt-i18n";

import type { ConnectionCatalogEntry, ConnectionRoute } from "./catalog.ts";
import {
  BearerConnectionTarget,
  PrimaryConnectionTarget,
  type ConnectionTarget,
  type PreparedConnection,
} from "./model.ts";

export type ConnectionRouteKind = "loopback";

export function connectionRouteId(target: ConnectionTarget): string {
  switch (target._tag) {
    case "PrimaryConnectionTarget":
      return "primary";
    case "BearerConnectionTarget":
      return target.connectionId;
  }
}

export function connectionRoutes(entry: ConnectionCatalogEntry): ReadonlyArray<ConnectionRoute> {
  return [{ target: entry.target, profile: entry.profile }, ...(entry.alternateRoutes ?? [])];
}

export function entryWithRoutes(
  entry: ConnectionCatalogEntry,
  routes: ReadonlyArray<ConnectionRoute>,
): ConnectionCatalogEntry {
  const [first, ...rest] = routes;
  if (first === undefined) {
    throw new Error("A saved environment needs at least one route.");
  }
  const { alternateRoutes: _previous, ...base } = entry;
  return {
    ...base,
    target: first.target,
    profile: first.profile,
    ...(rest.length === 0 ? {} : { alternateRoutes: rest }),
  };
}

export function routeEntry(
  entry: ConnectionCatalogEntry,
  route: ConnectionRoute,
): ConnectionCatalogEntry {
  return entryWithRoutes(entry, [route]);
}

function targetWithLabel(target: ConnectionTarget, label: string): ConnectionTarget {
  switch (target._tag) {
    case "PrimaryConnectionTarget":
      return new PrimaryConnectionTarget({ ...target, label });
    case "BearerConnectionTarget":
      return new BearerConnectionTarget({ ...target, label });
  }
}

/** Every route of an environment shows the name its server reports; null when all already do. */
export function routesWithLabel(
  routes: ReadonlyArray<ConnectionRoute>,
  label: string,
): ReadonlyArray<ConnectionRoute> | null {
  if (routes.every(({ target }) => target.label === label)) return null;
  return routes.map((route) => ({ ...route, target: targetWithLabel(route.target, label) }));
}

export function entryWithLabel(
  entry: ConnectionCatalogEntry,
  label: string,
): ConnectionCatalogEntry {
  const routes = routesWithLabel(connectionRoutes(entry), label);
  return routes === null ? entry : entryWithRoutes(entry, routes);
}

export function routeHttpBaseUrl(route: ConnectionRoute): string | null {
  if (route.target._tag === "PrimaryConnectionTarget") return route.target.httpBaseUrl;
  const profile = Option.getOrNull(route.profile);
  return profile?._tag === "BearerConnectionProfile" ? profile.httpBaseUrl : null;
}

export function insertRoute(
  routes: ReadonlyArray<ConnectionRoute>,
  route: ConnectionRoute,
  { aheadOfSameKind = false }: { readonly aheadOfSameKind?: boolean } = {},
): ReadonlyArray<ConnectionRoute> {
  return aheadOfSameKind ? [route, ...routes] : [...routes, route];
}

export function upsertRoute(
  routes: ReadonlyArray<ConnectionRoute>,
  route: ConnectionRoute,
): ReadonlyArray<ConnectionRoute> {
  const id = connectionRouteId(route.target);
  return routes.some((existing) => connectionRouteId(existing.target) === id)
    ? routes.map((existing) => (connectionRouteId(existing.target) === id ? route : existing))
    : // A route paired at a new address, such as localhost beside a saved
      // 127.0.0.1, goes first among its kind so its fresh credential connects.
      insertRoute(routes, route, { aheadOfSameKind: true });
}

export function findRouteToSameAddress(
  routes: ReadonlyArray<ConnectionRoute>,
  route: ConnectionRoute,
): ConnectionRoute | undefined {
  const key = routeAddressKey(route);
  return key === null ? undefined : routes.find((existing) => routeAddressKey(existing) === key);
}

export function pendingRouteOrder(
  pending: ReadonlyArray<string> | null,
  savedIds: ReadonlyArray<string>,
): ReadonlyArray<string> | null {
  if (pending === null || pending.length !== savedIds.length) return null;
  const saved = new Set(savedIds);
  if (!pending.every((id) => saved.has(id))) return null;
  return pending.some((id, index) => id !== savedIds[index]) ? pending : null;
}

export function connectionRouteKind(_route: ConnectionRoute): ConnectionRouteKind {
  return "loopback";
}

export function connectionRouteLabelText(_route: ConnectionRoute, resolve: M = mFallback): string {
  return resolve(msg("Local"));
}

export const connectionRouteAddress = routeHttpBaseUrl;

function routeAddressKey(route: ConnectionRoute): string | null {
  return routeHttpBaseUrl(route)?.replace(/\/+$/, "") ?? null;
}

export const hasSavedBearerRoute = (entry: ConnectionCatalogEntry) =>
  connectionRoutes(entry).some(({ target }) => target._tag === "BearerConnectionTarget");

export const usableRoutes = connectionRoutes;

export function routesAfterRemoving(routes: ReadonlyArray<ConnectionRoute>, removedId: string) {
  return routes.filter(({ target }) => connectionRouteId(target) !== removedId);
}

export function canRemoveRoute(routes: ReadonlyArray<ConnectionRoute>, route: ConnectionRoute) {
  return routesAfterRemoving(routes, connectionRouteId(route.target)).length > 0;
}

function directAddressKind(hostname: string, tailscale = false) {
  if (isLocalLoopbackHost(hostname)) return "loopback";
  if (tailscale || isTailnetHost(hostname)) return "tailnet";
  if (isSharedAddressSpaceHost(hostname)) return "vpn";
  return isPrivateNetworkHost(hostname) ? "lan" : "public";
}

/**
 * Whether uploads reach the server with no relay, tunnel, or forward between. Only then may a
 * file pass the usual size cap, and the server checks the same from its side.
 *
 * `tailscalePeer` is the server's word that this socket's peer has a Tailscale address. A name
 * alone cannot show that: a short MagicDNS name such as `desk` can also resolve on the LAN.
 */
export function isDirectUploadConnection(
  connection: Pick<PreparedConnection, "target" | "httpBaseUrl"> | null,
  tailscalePeer = false,
): boolean {
  const tag = connection?.target._tag;
  if (tag !== "PrimaryConnectionTarget" && tag !== "BearerConnectionTarget") return false;
  try {
    const kind = directAddressKind(new URL(connection!.httpBaseUrl).hostname, tailscalePeer);
    return kind === "loopback" || kind === "tailnet" || kind === "vpn";
  } catch {
    return false;
  }
}
