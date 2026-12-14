import * as Schema from "effect/Schema";

import { IsoDateTime, TrimmedNonEmptyString } from "./baseSchemas.ts";

const CreditAmount = Schema.Finite.check(Schema.isGreaterThanOrEqualTo(0));

/** A provider-reported credit or extra-usage amount, never inferred from token cost; absent means unknown. */
export const CreditBalance = Schema.Struct({
  label: TrimmedNonEmptyString,
  /** Remaining amount, only when the provider reports it. */
  balance: Schema.optional(CreditAmount),
  used: Schema.optional(CreditAmount),
  /** A missing limit does not mean unlimited. */
  limit: Schema.optional(CreditAmount),
  /** An ISO 4217 currency code, or a provider unit such as `credits`. */
  unit: TrimmedNonEmptyString,
  unlimited: Schema.optional(Schema.Boolean),
  enabled: Schema.optional(Schema.Boolean),
  observedAt: IsoDateTime,
});
export type CreditBalance = typeof CreditBalance.Type;
