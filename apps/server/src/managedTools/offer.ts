// oxlint-disable effecttsgo/node-builtin-import -- The offer id is Noli's SHA-256 field hash; node:crypto computes it.
/**
 * Offers for managed tools, ported from Noli's `provider_cli_updates.rs`: an install names the
 * exact offer the user saw, and a recheck that finds anything else installs nothing.
 */
import * as NodeCrypto from "node:crypto";

import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

export interface ManagedToolOffer {
  /** 32 lowercase hex characters. */
  readonly id: string;
  readonly tool: string;
  readonly version: string;
}

export class ManagedToolOfferStaleError extends Schema.TaggedError<ManagedToolOfferStaleError>()(
  "ManagedToolOfferStaleError",
  { tool: Schema.String },
) {
  override get message(): string {
    return `The ${this.tool} update offer is no longer current. Check for updates and try again.`;
  }
}

/**
 * Noli's `Release::offer`: each field as its u64 big-endian byte length then its UTF-8 bytes,
 * hashed with SHA-256; the id is the first 16 bytes in hex. `fields` starts with the tool key and
 * version, then every published identity the install depends on (digests, package names).
 */
export function offerId(fields: ReadonlyArray<string>): string {
  const hash = NodeCrypto.createHash("sha256");
  const length = Buffer.alloc(8);
  for (const field of fields) {
    const bytes = Buffer.from(field, "utf8");
    length.writeBigUInt64BE(BigInt(bytes.length));
    hash.update(length);
    hash.update(bytes);
  }
  return hash.digest().subarray(0, 16).toString("hex");
}

export const makeOffer = (
  tool: string,
  version: string,
  identity: ReadonlyArray<string>,
): ManagedToolOffer => ({ id: offerId([tool, version, ...identity]), tool, version });

/** Admission: the click must name the offer that is published now. */
export const admitOffer = (
  tool: string,
  published: ManagedToolOffer | null,
  requestedId: string,
): Effect.Effect<ManagedToolOffer, ManagedToolOfferStaleError> =>
  published !== null && published.id === requestedId
    ? Effect.succeed(published)
    : Effect.fail(new ManagedToolOfferStaleError({ tool }));

export interface CheckedRelease<A> {
  readonly offer: ManagedToolOffer;
  readonly release: A;
}

export type OfferInstallOutcome<B> =
  | { readonly _tag: "Installed"; readonly offer: ManagedToolOffer; readonly installed: B }
  /** The recheck found a different release, or none; publish `offer` and install nothing. */
  | { readonly _tag: "Stale"; readonly offer: ManagedToolOffer | null };

/**
 * Noli's `run_provider_cli_install`: rechecks the source after admission and installs only when
 * the recheck yields the expected offer id.
 */
export const installOffer = Effect.fn("ManagedToolOffer.install")(function* <
  A,
  B,
  E1,
  R1,
  E2,
  R2,
>(input: {
  readonly expectedId: string;
  readonly check: Effect.Effect<CheckedRelease<A> | null, E1, R1>;
  readonly install: (release: A) => Effect.Effect<B, E2, R2>;
}): Effect.fn.Return<OfferInstallOutcome<B>, E1 | E2, R1 | R2> {
  const checked = yield* input.check;
  if (checked === null || checked.offer.id !== input.expectedId) {
    return { _tag: "Stale", offer: checked?.offer ?? null };
  }
  const installed = yield* input.install(checked.release);
  return { _tag: "Installed", offer: checked.offer, installed };
});
