/**
 * `fleet.secrets` operations, after Noli's `secrets_sync::SecretOp`. Only public keys, leases,
 * ciphertext, status and vetoes are serialised; plaintext has no schema here.
 */
import { AccountId, FLEET_MAX_AUTHORS, FleetOpId } from "@noli/contracts";
import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

import { FleetLease } from "./FleetLease.ts";
import { FleetSealingPublicKey, FleetSecretEnvelope, FleetSecretVersion } from "./FleetSecrets.ts";

const Author = FleetOpId.fields.author;

export const FleetSecretValue = Schema.Union([
  /** A machine's sealing public key; only its own. */
  Schema.Struct({
    kind: Schema.Literal("key"),
    instanceId: Author,
    publicKey: FleetSealingPublicKey,
  }),
  /** The refresh lease; signed only by its holder. */
  Schema.Struct({ kind: Schema.Literal("lease"), ...FleetLease.fields }),
  /** A sealed credential, versioned by lease epoch and sequence. */
  Schema.Struct({ kind: Schema.Literal("envelope"), ...FleetSecretEnvelope.fields }),
  /**
   * Ends the envelope `generation`: for good, or kept by the signing author alone. Signed by that
   * envelope's author or one of its recipients.
   */
  Schema.Struct({
    kind: Schema.Literal("withdraw"),
    accountId: AccountId,
    version: FleetSecretVersion,
    generation: FleetOpId,
    retainLocal: Schema.Boolean,
  }),
  /** Only the author that kept a withdrawn credential may share it again. */
  Schema.Struct({
    kind: Schema.Literal("reenable"),
    accountId: AccountId,
    withdrawal: FleetOpId,
  }),
  /** The lease holder found the credential of `version` refused; every copy needs a sign-in. */
  Schema.Struct({
    kind: Schema.Literal("needs_sign_in"),
    accountId: AccountId,
    version: FleetSecretVersion,
    holder: Author,
  }),
  /** The signer's veto on a recipient, or its withdrawal; each signer's latest one stands. */
  Schema.Struct({ kind: Schema.Literal("grant"), instanceId: Author, granted: Schema.Boolean }),
]);
export type FleetSecretValue = typeof FleetSecretValue.Type;
export type FleetSecretEncoded = typeof FleetSecretValue.Encoded;

const decode = Schema.decodeUnknownExit(FleetSecretValue, { onExcessProperty: "error" });
export const encodeFleetSecretValue = Schema.encodeSync(FleetSecretValue);

const isAccountId = Schema.is(AccountId);

/** The journal key of an operation: one key per account and effect, as Noli keys them. */
export const fleetSecretKey = (value: FleetSecretValue): string => {
  switch (value.kind) {
    case "key":
      return `key.${value.instanceId}`;
    case "lease":
      return `lease.${value.accountId}`;
    case "envelope":
      return `account.${value.accountId}`;
    case "withdraw":
      return `withdraw.${value.accountId}`;
    case "reenable":
      return `reenable.${value.accountId}`;
    case "needs_sign_in":
      return `status.${value.accountId}`;
    case "grant":
      return `grant.${value.instanceId}`;
  }
};

const validFor = (value: FleetSecretValue, author: string): boolean => {
  switch (value.kind) {
    case "key":
      return value.instanceId === author && value.publicKey.some((byte) => byte !== 0);
    case "lease":
      return value.holder === author;
    case "envelope": {
      if (
        value.author !== author ||
        !isAccountId(value.accountId) ||
        value.version.epoch === 0 ||
        value.version.sequence === 0 ||
        value.recipients.length > FLEET_MAX_AUTHORS
      ) {
        return false;
      }
      // Sealing orders recipients by UTF-8 bytes; a duplicate or reorder is a forged envelope.
      return value.recipients.every(
        (recipient, index) =>
          index === 0 ||
          Buffer.compare(
            Buffer.from(value.recipients[index - 1]!.instanceId),
            Buffer.from(recipient.instanceId),
          ) < 0,
      );
    }
    case "withdraw":
    case "needs_sign_in":
      return (
        value.version.epoch > 0 &&
        value.version.sequence > 0 &&
        (value.kind === "withdraw" || value.holder === author)
      );
    case "reenable":
      return true;
    case "grant":
      return value.instanceId !== author;
  }
};

/** The decoded operation, or `undefined` when it is malformed or not `author`'s to sign. */
export const fleetSecretValueOf = (
  op: { readonly key: string; readonly payload: unknown },
  author: string,
): FleetSecretValue | undefined => {
  const value = decode(op.payload);
  if (Exit.isFailure(value)) return undefined;
  return fleetSecretKey(value.value) === op.key && validFor(value.value, author)
    ? value.value
    : undefined;
};
