import type { CreditBalance } from "@noli/contracts";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

type Credits = { readonly credits?: ReadonlyArray<CreditBalance> };

const decodeClaudeExtraUsage = Schema.decodeUnknownOption(
  Schema.Struct({
    is_enabled: Schema.optional(Schema.NullOr(Schema.Boolean)),
    used_credits: Schema.optional(Schema.NullOr(Schema.Number)),
    monthly_limit: Schema.optional(Schema.NullOr(Schema.Number)),
    currency: Schema.optional(Schema.NullOr(Schema.String)),
    decimal_places: Schema.optional(Schema.NullOr(Schema.Number)),
  }),
);

const decodeCodexCredits = Schema.decodeUnknownOption(
  Schema.Struct({
    credits: Schema.Struct({
      balance: Schema.optional(Schema.NullOr(Schema.String)),
      hasCredits: Schema.Boolean,
      unlimited: Schema.Boolean,
    }),
  }),
);

/** A finite, non-negative amount, or undefined when the provider did not report one. */
function amount(value: number | string | null | undefined): number | undefined {
  if (value === null || value === undefined || value === "") return undefined;
  const parsed = Number(value);
  return Number.isFinite(parsed) && parsed >= 0 ? parsed : undefined;
}

/**
 * Claude's `extra_usage` bucket as a credit. `used_credits` and `monthly_limit` are minor units of
 * `currency` when the response names `decimal_places`; the percent window stays for routing.
 */
export function claudeExtraUsageCredits(extraUsage: unknown, observedAt: string): Credits {
  const extra = Option.getOrUndefined(decodeClaudeExtraUsage(extraUsage));
  if (!extra) return {};
  const decimals = extra.decimal_places;
  const scale =
    typeof decimals === "number" && Number.isInteger(decimals) && decimals >= 0 && decimals <= 6
      ? 10 ** decimals
      : 1;
  const used = amount(extra.used_credits);
  const limit = amount(extra.monthly_limit);
  const currency = extra.currency?.trim();
  return {
    credits: [
      {
        label: "Extra usage",
        ...(used !== undefined ? { used: used / scale } : {}),
        ...(limit !== undefined ? { limit: limit / scale } : {}),
        unit: currency && currency.length <= 64 ? currency : "credits",
        ...(typeof extra.is_enabled === "boolean" ? { enabled: extra.is_enabled } : {}),
        observedAt,
      },
    ],
  };
}

/** Codex's `CreditsSnapshot` on the main rate-limit snapshot; its balance arrives as a decimal string. */
export function codexCredits(snapshot: unknown, observedAt: string): Credits {
  const decoded = Option.getOrUndefined(decodeCodexCredits(snapshot));
  if (!decoded) return {};
  const { credits } = decoded;
  const balance = amount(credits.balance?.trim());
  return {
    credits: [
      {
        label: "Credits",
        ...(balance !== undefined ? { balance } : {}),
        unit: "credits",
        unlimited: credits.unlimited,
        enabled: credits.hasCredits,
        observedAt,
      },
    ],
  };
}
