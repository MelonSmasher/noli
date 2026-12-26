import { EnvironmentId } from "@noli/contracts";
import { isLocalLoopbackHost } from "@noli/shared/hostClassification";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import {
  BearerConnectionTarget,
  ConnectionVersionSkew,
  PrimaryConnectionTarget,
  type ConnectionTarget,
} from "./model.ts";

const ConnectionProfileBase = {
  connectionId: Schema.String,
  environmentId: EnvironmentId,
  label: Schema.String,
};

const loopbackUrl = (protocol: "http:" | "ws:") =>
  Schema.String.check(
    Schema.makeFilter((value) => {
      try {
        const url = new URL(value);
        return (
          url.protocol === protocol &&
          isLocalLoopbackHost(url.hostname) &&
          !url.username &&
          !url.password
        );
      } catch {
        return false;
      }
    }),
  );

export class BearerConnectionProfile extends Schema.TaggedClass<BearerConnectionProfile>()(
  "BearerConnectionProfile",
  {
    ...ConnectionProfileBase,
    httpBaseUrl: loopbackUrl("http:"),
    wsBaseUrl: loopbackUrl("ws:"),
  },
) {}

export const ConnectionProfile = BearerConnectionProfile;
export type ConnectionProfile = typeof ConnectionProfile.Type;

export interface ConnectionRoute {
  readonly target: ConnectionTarget;
  readonly profile: Option.Option<ConnectionProfile>;
}

export interface ConnectionCatalogEntry {
  readonly target: ConnectionTarget;
  readonly profile: Option.Option<ConnectionProfile>;
  readonly alternateRoutes?: ReadonlyArray<ConnectionRoute>;
  readonly enabled: boolean;
  readonly pinned?: boolean;
  readonly unsupportedReason?: string;
  /** Set with `unsupportedReason` when the verdict was a protocol mismatch; older entries carry the reason alone. */
  readonly versionSkew?: ConnectionVersionSkew;
  /**
   * Saving it failed only because no OS keyring could encrypt it, so it and its credential live in
   * memory until Noli quits. `EnvironmentRegistry.remember` retries the save.
   */
  readonly sessionOnly?: true;
  /**
   * Its platform paused it, as a phone does in the background or while a Mesh listener refuses:
   * disconnected and shown offline, its cached data kept and shown, apart from the user's switch.
   */
  readonly suspended?: true;
}

export class BearerConnectionCredential extends Schema.TaggedClass<BearerConnectionCredential>()(
  "BearerConnectionCredential",
  {
    token: Schema.String,
  },
) {}

export const ConnectionCredential = BearerConnectionCredential;
export type ConnectionCredential = typeof ConnectionCredential.Type;

export class PrimaryConnectionRegistration extends Schema.TaggedClass<PrimaryConnectionRegistration>()(
  "PrimaryConnectionRegistration",
  {
    target: PrimaryConnectionTarget,
  },
) {}

export class BearerConnectionRegistration extends Schema.TaggedClass<BearerConnectionRegistration>()(
  "BearerConnectionRegistration",
  {
    target: BearerConnectionTarget,
    profile: BearerConnectionProfile,
    credential: ConnectionCredential,
    /**
     * The platform's own verdict that this server cannot be used yet, as when a paired server
     * refused a Mesh session for a protocol mismatch. The entry stays paused until a later
     * registration without it or `setCompatibility(null)`; the user's switch does not lift it.
     */
    unsupported: Schema.optionalKey(
      Schema.Struct({
        reason: Schema.String,
        versionSkew: Schema.optionalKey(ConnectionVersionSkew),
      }),
    ),
    /**
     * Installs a new platform entry suspended, so it never starts connecting before the platform
     * resumes it with `EnvironmentRegistry.setPlatformSuspended`. Ignored once the entry exists.
     */
    suspended: Schema.optionalKey(Schema.Literal(true)),
  },
) {}

export const ConnectionRegistration = BearerConnectionRegistration;
export type ConnectionRegistration = typeof ConnectionRegistration.Type;

/**
 * The primary stays on same-origin cookie auth
 * (`PrimaryConnectionRegistration`); secondary local backends live on a
 * separate loopback origin and authenticate with a bearer token minted from
 * their bootstrap credential (`BearerConnectionRegistration`).
 */
export const PlatformConnectionRegistration = Schema.Union([
  PrimaryConnectionRegistration,
  BearerConnectionRegistration,
]);
export type PlatformConnectionRegistration = typeof PlatformConnectionRegistration.Type;

export function connectionRegistrationCatalogEntry(
  registration: ConnectionRegistration | PrimaryConnectionRegistration,
): ConnectionCatalogEntry {
  switch (registration._tag) {
    case "PrimaryConnectionRegistration":
      return {
        target: registration.target,
        profile: Option.none(),
        enabled: true,
      };
    case "BearerConnectionRegistration":
      return {
        target: registration.target,
        profile: Option.some(registration.profile),
        enabled: true,
        ...(registration.unsupported === undefined
          ? {}
          : {
              unsupportedReason: registration.unsupported.reason,
              ...(registration.unsupported.versionSkew === undefined
                ? {}
                : { versionSkew: registration.unsupported.versionSkew }),
            }),
      };
  }
}
