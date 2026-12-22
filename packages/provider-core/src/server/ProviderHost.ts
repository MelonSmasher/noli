import type {
  BackgroundScope,
  ChatAttachment,
  FleetUsageReadingStatus,
  ProviderInstanceId,
  ServerProviderUsageLimits,
  ServerSettings,
  ServerSettingsError,
} from "@noli/contracts";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";
import type * as Option from "effect/Option";
import type * as Scope from "effect/Scope";
import type * as Stream from "effect/Stream";

import type { ProviderCompatibilityLookup } from "./compatibility.ts";
import type { ProviderCredentialError } from "./errors.ts";

export interface ProviderHostPaths {
  readonly cwd: string;
  readonly baseDir: string;
  readonly stateDir: string;
  readonly providerStatusCacheDir: string;
  /** Where chat attachments are stored; agents that sandbox file reads must be granted it. */
  readonly attachmentsDir: string;
}

export interface ProviderCredentials {
  /** Instances whose bindings are equal share these credentials. */
  readonly binding: { readonly owner: "noli"; readonly key: string };
  readonly get: Effect.Effect<Option.Option<Uint8Array>, ProviderCredentialError>;
  /** `signIn`: the user just signed in on this machine; anything else renews what is stored. */
  readonly set: (
    credentials: Uint8Array,
    options?: { readonly signIn?: boolean },
  ) => Effect.Effect<void, ProviderCredentialError>;
  readonly remove: Effect.Effect<void, ProviderCredentialError>;
}

/**
 * `local`: the instance is not a fleet account the fleet reads, so it reads its own limits.
 * `read`: this machine reads the account for the fleet. `follow`: another machine does, and this
 * one shows its readings.
 */
export type FleetUsageRole = "local" | "read" | "follow";

/**
 * What a reader was asked for: `answered` goes with the reading it then publishes. When `urgent`,
 * an urgent ask is among them, which only a read begun now answers.
 */
export interface FleetUsageTicket {
  readonly answered: Readonly<Record<string, number>>;
  readonly urgent: boolean;
}

/** One reading of a fleet account as its reader shared it, for a follower's snapshot. */
export interface FleetFollowedReading {
  readonly limits: ServerProviderUsageLimits;
  readonly label?: string | undefined;
}

/** One machine per fleet account reads its usage limits; the others follow its readings. */
export interface ProviderFleetUsage {
  readonly role: (instanceId: ProviderInstanceId) => Effect.Effect<FleetUsageRole>;
  /** Called by the reader as a read begins, so its reading answers only what was asked before. */
  readonly begin: (instanceId: ProviderInstanceId) => Effect.Effect<FleetUsageTicket>;
  /** The reader shares a reading it made and applied. */
  readonly publish: (
    instanceId: ProviderInstanceId,
    reading: FleetFollowedReading,
    ticket: FleetUsageTicket,
  ) => Effect.Effect<void>;
  /** The reader's latest attempt, whether it read or not: how followers know it is alive. */
  readonly attempt: (
    instanceId: ProviderInstanceId,
    status: FleetUsageReadingStatus,
  ) => Effect.Effect<void>;
  /**
   * A follower asks the reader for a fresher reading. An urgent request waits, bounded, for the
   * reading that answers it and returns it; `capable` says this machine could read the account
   * itself if the reader cannot.
   */
  readonly request: (
    instanceId: ProviderInstanceId,
    options: { readonly urgent: boolean; readonly capable: boolean },
  ) => Effect.Effect<FleetFollowedReading | undefined>;
  /** The fleet's readings as they arrive, on every machine the fleet reads the account for. */
  readonly followed: (instanceId: ProviderInstanceId) => Stream.Stream<FleetFollowedReading>;
  /** Fleet demand this machine, as reader, answers; `true` is urgent. */
  readonly demands: (instanceId: ProviderInstanceId) => Stream.Stream<boolean>;
}

export class ProviderHost extends Context.Service<
  ProviderHost,
  {
    readonly paths: ProviderHostPaths;
    readonly settings: {
      readonly get: Effect.Effect<ServerSettings, ServerSettingsError>;
      /** Runs `use` on a settings snapshot that no settings write can change until it finishes. */
      readonly withSnapshot: <A, E, R>(
        use: (settings: ServerSettings) => Effect.Effect<A, E, R>,
      ) => Effect.Effect<A, E | ServerSettingsError, R>;
      readonly changes: Stream.Stream<ServerSettings>;
      /** Changes buffered from the moment the scoped subscription is acquired. */
      readonly subscribe: Effect.Effect<Stream.Stream<ServerSettings>, never, Scope.Scope>;
    };
    readonly shouldRunBackgroundWork: (scope: BackgroundScope) => Effect.Effect<boolean>;
    /** Completes once server startup finishes; first provider checks wait for it. */
    readonly awaitServerReady?: Effect.Effect<void>;
    /** Whether another server is running on this base directory, sharing its tools and caches. */
    readonly isBaseDirShared?: Effect.Effect<boolean>;
    /** Absolute attachment path, or null if the ID does not resolve inside attachmentsDir. */
    readonly resolveAttachmentPath: (attachment: ChatAttachment) => string | null;
    readonly resolveExtractedTextPath?: (path: string) => Effect.Effect<string | undefined>;
    /**
     * Counts a running agent for local server discovery, so listeners carrying its
     * NOLI_THREAD_ID show under its thread. Call the returned function when it stops.
     */
    readonly trackAgent?: () => () => void;
    readonly credentials: (
      namespace: string,
      bindingId: string,
    ) => Effect.Effect<ProviderCredentials>;
    /** A driver declares its minimum version in the policy and asks here, not in a constant. */
    readonly compatibility: ProviderCompatibilityLookup;
    /** Absent outside a fleet: every instance then reads its own limits. */
    readonly fleetUsage?: ProviderFleetUsage;
  }
>()("@noli/provider-core/server/ProviderHost") {}
