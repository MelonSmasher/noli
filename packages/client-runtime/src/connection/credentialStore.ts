import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";

import type { ConnectionCredential } from "./catalog.ts";
import type { ConnectionAttemptError } from "./model.ts";

/** What a platform supplies: credentials it keeps in its own storage. */
export interface PlatformConnectionCredentialStore {
  readonly get: (
    connectionId: string,
  ) => Effect.Effect<Option.Option<ConnectionCredential>, ConnectionAttemptError>;
  readonly put: (
    connectionId: string,
    credential: ConnectionCredential,
  ) => Effect.Effect<void, ConnectionAttemptError>;
  readonly remove: (connectionId: string) => Effect.Effect<void, ConnectionAttemptError>;
}

export class ConnectionCredentialStore extends Context.Service<
  ConnectionCredentialStore,
  PlatformConnectionCredentialStore & {
    /**
     * Holds a credential in memory only, for a connection no keyring could save. `get` returns it
     * ahead of the platform's copy until `removeSession` or `remove`; it never reaches storage.
     */
    readonly putSession: (
      connectionId: string,
      credential: ConnectionCredential,
    ) => Effect.Effect<void>;
    readonly removeSession: (connectionId: string) => Effect.Effect<void>;
  }
>()("@noli/client-runtime/connection/credentialStore/ConnectionCredentialStore") {}

export const make = (platform: PlatformConnectionCredentialStore) => {
  const session = new Map<string, ConnectionCredential>();
  return ConnectionCredentialStore.of({
    get: Effect.fn("ConnectionCredentialStore.get")(function (connectionId) {
      const held = session.get(connectionId);
      return held === undefined ? platform.get(connectionId) : Effect.succeedSome(held);
    }),
    put: Effect.fn("ConnectionCredentialStore.put")(function* (connectionId, credential) {
      yield* platform.put(connectionId, credential);
      session.delete(connectionId);
    }),
    remove: Effect.fn("ConnectionCredentialStore.remove")(function* (connectionId) {
      session.delete(connectionId);
      yield* platform.remove(connectionId);
    }),
    putSession: Effect.fn("ConnectionCredentialStore.putSession")(
      function (connectionId, credential) {
        return Effect.sync(() => void session.set(connectionId, credential));
      },
    ),
    removeSession: Effect.fn("ConnectionCredentialStore.removeSession")(function (connectionId) {
      return Effect.sync(() => void session.delete(connectionId));
    }),
  });
};

/** A store that lives only as long as its layer, for tests and other throwaway runtimes. */
export const layerMemory = (initial: Iterable<readonly [string, ConnectionCredential]> = []) =>
  Layer.sync(ConnectionCredentialStore, () => {
    const stored = new Map(initial);
    return make({
      get: (connectionId) => Effect.sync(() => Option.fromNullishOr(stored.get(connectionId))),
      put: (connectionId, credential) =>
        Effect.sync(() => void stored.set(connectionId, credential)),
      remove: (connectionId) => Effect.sync(() => void stored.delete(connectionId)),
    });
  });
