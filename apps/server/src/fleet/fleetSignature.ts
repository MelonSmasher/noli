// oxlint-disable effecttsgo/node-builtin-import -- Ed25519 and SHA-256 come from node:crypto; Effect has no Ed25519.
import * as NodeCrypto from "node:crypto";

import {
  type FleetOperation,
  type FleetUnsignedOperation,
  fleetSignableBytes,
} from "@noli/contracts";
import * as Effect from "effect/Effect";

const PKCS8_SEED_PREFIX = Buffer.from("302e020100300506032b657004220420", "hex");
const SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");
export const FLEET_SEED_BYTES = 32;
const PUBLIC_KEY_BYTES = 32;
const SIGNATURE_BYTES = 64;

// Ed25519 group order L, little-endian: RFC 8032 refuses a signature whose S is not below it.
const GROUP_ORDER = Buffer.from(
  "edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010",
  "hex",
);

// Encodings (sign bit cleared) of points of order 1, 2, 4 and 8, including the non-canonical
// y = p and y = p + 1. OpenSSL accepts them; ed25519-dalek's `verify_strict` and libsodium do not.
const SMALL_ORDER_POINTS = [
  "0000000000000000000000000000000000000000000000000000000000000000",
  "0100000000000000000000000000000000000000000000000000000000000000",
  "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05",
  "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a",
  "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
  "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
  "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
].map((hex) => Buffer.from(hex, "hex"));

const hasSmallOrder = (point: Uint8Array): boolean => {
  const masked = Buffer.from(point);
  masked[31] = masked[31]! & 0x7f;
  return SMALL_ORDER_POINTS.some((candidate) => candidate.equals(masked));
};

const scalarBelowOrder = (scalar: Uint8Array): boolean => {
  for (let index = 31; index >= 0; index -= 1) {
    if (scalar[index]! !== GROUP_ORDER[index]!) return scalar[index]! < GROUP_ORDER[index]!;
  }
  return false;
};

/** A peer's or this machine's verifying key, already checked to be usable. */
export interface FleetPublicKey {
  readonly bytes: Uint8Array;
  readonly key: NodeCrypto.KeyObject;
}

/** `undefined` for anything but 32 bytes of a key outside the small-order subgroup. */
export const fleetPublicKey = (bytes: Uint8Array): FleetPublicKey | undefined => {
  if (bytes.byteLength !== PUBLIC_KEY_BYTES || hasSmallOrder(bytes)) return undefined;
  try {
    const key = NodeCrypto.createPublicKey({
      key: Buffer.concat([SPKI_PREFIX, bytes]),
      format: "der",
      type: "spki",
    });
    return { bytes: Uint8Array.from(bytes), key };
  } catch {
    return undefined;
  }
};

export const fleetPrivateKeyFromSeed = (seed: Uint8Array): NodeCrypto.KeyObject =>
  NodeCrypto.createPrivateKey({
    key: Buffer.concat([PKCS8_SEED_PREFIX, seed]),
    format: "der",
    type: "pkcs8",
  });

export const fleetPublicKeyBytes = (privateKey: NodeCrypto.KeyObject): Uint8Array =>
  Uint8Array.from(
    NodeCrypto.createPublicKey(privateKey)
      .export({ format: "der", type: "spki" })
      .subarray(SPKI_PREFIX.byteLength),
  );

/** Authors are self-certifying: lowercase hex SHA-256 of the raw public key. */
export const fleetAuthorOf = (publicKey: Uint8Array): string =>
  NodeCrypto.createHash("sha256").update(publicKey).digest("hex");

// The callback forms run on libuv's pool, keeping crypto off the event loop (Noli rule 4).
export const signFleetOperation = (
  privateKey: NodeCrypto.KeyObject,
  op: FleetUnsignedOperation,
): Effect.Effect<FleetOperation> =>
  Effect.callback<FleetOperation>((resume) => {
    NodeCrypto.sign(null, fleetSignableBytes(op), privateKey, (error, signature) => {
      resume(
        error
          ? Effect.die(error)
          : Effect.succeed({
              id: op.id,
              group: op.group,
              domain: op.domain,
              key: op.key,
              payload: op.payload,
              context: op.context,
              signature: signature.toString("base64"),
            }),
      );
    });
  });

const decodeSignature = (encoded: string): Buffer | undefined => {
  const bytes = Buffer.from(encoded, "base64");
  // Buffer decoding tolerates junk and loose padding bits; only the exact encoding is accepted.
  return bytes.byteLength === SIGNATURE_BYTES && bytes.toString("base64") === encoded
    ? bytes
    : undefined;
};

/** Strict: canonical base64, S below the group order and no small-order R, then Ed25519. */
export const verifyFleetOperation = (
  publicKey: FleetPublicKey,
  op: FleetOperation,
): Effect.Effect<boolean> => {
  const signature = decodeSignature(op.signature);
  if (
    signature === undefined ||
    hasSmallOrder(signature.subarray(0, 32)) ||
    !scalarBelowOrder(signature.subarray(32))
  ) {
    return Effect.succeed(false);
  }
  return Effect.callback<boolean>((resume) => {
    NodeCrypto.verify(null, fleetSignableBytes(op), publicKey.key, signature, (error, valid) => {
      resume(Effect.succeed(!error && valid));
    });
  });
};
