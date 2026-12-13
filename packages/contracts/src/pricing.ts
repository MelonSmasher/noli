import * as Schema from "effect/Schema";

import { NonNegativeInt, TrimmedNonEmptyString } from "./baseSchemas.ts";

/**
 * Model prices for usage costs. Feed prices come from the signed model-data document; a user
 * price wins from its effective time and is never backdated. A null rate is unknown, never zero.
 */

/** USD per million tokens. */
export const PricePerMillion = Schema.Number.check(
  Schema.isFinite(),
  Schema.isGreaterThanOrEqualTo(0),
  Schema.isLessThanOrEqualTo(100_000),
);
export type PricePerMillion = typeof PricePerMillion.Type;

export const PriceRates = Schema.Struct({
  input: Schema.NullOr(PricePerMillion),
  output: Schema.NullOr(PricePerMillion),
  cacheRead: Schema.NullOr(PricePerMillion),
  cacheWrite: Schema.NullOr(PricePerMillion),
});
export type PriceRates = typeof PriceRates.Type;

export const PriceSource = Schema.Literals(["feed", "user"]);
export type PriceSource = typeof PriceSource.Type;

export const PriceModel = TrimmedNonEmptyString.check(Schema.isMaxLength(512));
export type PriceModel = typeof PriceModel.Type;

/** Immutable; `id` is a digest of the other fields, so a cost pinned to it stays explainable. */
export const PriceCard = Schema.Struct({
  id: TrimmedNonEmptyString,
  model: PriceModel,
  rates: PriceRates,
  source: PriceSource,
});
export type PriceCard = typeof PriceCard.Type;

/** A card in force for a model from `effectiveFromMs`. */
export const PriceView = Schema.Struct({
  card: PriceCard,
  effectiveFromMs: NonNegativeInt,
});
export type PriceView = typeof PriceView.Type;

export const PricingStatus = Schema.Struct({
  /** The last successful check of the publisher; null while on the bundled copy. */
  checkedAtMs: Schema.NullOr(NonNegativeInt),
  /** Models the current feed document prices. */
  models: NonNegativeInt,
});
export type PricingStatus = typeof PricingStatus.Type;
