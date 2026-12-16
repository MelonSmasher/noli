import type { FleetOperation, FleetUnsignedOperation } from "@noli/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import {
  FLEET_SEED_BYTES,
  type FleetPublicKey,
  fleetAuthorOf,
  fleetPrivateKeyFromSeed,
  fleetPublicKey,
  fleetPublicKeyBytes,
  signFleetOperation,
} from "./fleetSignature.ts";

const SIGNING_SEED_SECRET = "fleet-signing-seed";

export class FleetSigningKeyInvalidError extends Schema.TaggedError<FleetSigningKeyInvalidError>()(
  "FleetSigningKeyInvalidError",
  { byteLength: Schema.Number },
) {
  override get message(): string {
    return `The stored fleet signing key has ${this.byteLength} bytes, not ${FLEET_SEED_BYTES}.`;
  }
}

/** This machine's fleet signing key. The seed stays in the secret store and never leaves the machine. */
export class FleetIdentity extends Context.Service<
  FleetIdentity,
  {
    readonly author: string;
    readonly publicKey: FleetPublicKey;
    readonly sign: (op: FleetUnsignedOperation) => Effect.Effect<FleetOperation>;
  }
>()("noli/fleet/FleetIdentity") {}

const fromSeed = Effect.fn("FleetIdentity.fromSeed")(function* (seed: Uint8Array) {
  if (seed.byteLength !== FLEET_SEED_BYTES) {
    return yield* new FleetSigningKeyInvalidError({ byteLength: seed.byteLength });
  }
  const privateKey = fleetPrivateKeyFromSeed(seed);
  const bytes = fleetPublicKeyBytes(privateKey);
  const publicKey = fleetPublicKey(bytes);
  // A clamped seed always yields a prime-order point; this guards the import, not the math.
  if (publicKey === undefined) return yield* Effect.die("Fleet public key import failed.");
  return FleetIdentity.of({
    author: fleetAuthorOf(bytes),
    publicKey,
    sign: Effect.fn("FleetIdentity.sign")((op: FleetUnsignedOperation) =>
      signFleetOperation(privateKey, op),
    ),
  });
});

const make = Effect.gen(function* () {
  const secrets = yield* ServerSecretStore.ServerSecretStore;
  return yield* fromSeed(yield* secrets.getOrCreateRandom(SIGNING_SEED_SECRET, FLEET_SEED_BYTES));
});

export const layer = Layer.effect(FleetIdentity, make);

/** A fixed key, for tests and fixed vectors. */
export const layerFromSeed = (seed: Uint8Array) => Layer.effect(FleetIdentity, fromSeed(seed));
