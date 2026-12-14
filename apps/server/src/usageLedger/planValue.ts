/**
 * Plan value: what a subscription account's turns would have cost at API prices, over its
 * monthly plan price prorated to the period. Only known costs count; any unpriced or partly
 * priced turn marks the value and the ratio as a floor.
 */
import type { FleetUsagePlanValue, FleetUsagePlanValues } from "@noli/contracts";

const AVERAGE_MONTH_MS = 30.4375 * 24 * 3_600_000;

/** Null without a positive price, a known value or a period. */
export const planValueRatio = (
  valueMicros: number | null,
  monthlyPriceUsd: number | null,
  periodMs: number,
): number | null => {
  if (monthlyPriceUsd === null || !Number.isFinite(monthlyPriceUsd) || monthlyPriceUsd <= 0) {
    return null;
  }
  if (valueMicros === null || periodMs <= 0) return null;
  return valueMicros / 1_000_000 / ((monthlyPriceUsd * periodMs) / AVERAGE_MONTH_MS);
};

export interface AccountSubscriptionValue {
  readonly accountId: string;
  readonly turns: number;
  /** The sum of the known costs; null when no turn was priced. */
  readonly valueMicros: number | null;
  readonly partial: boolean;
}

export const planValues = (
  accounts: ReadonlyArray<AccountSubscriptionValue>,
  prices: Readonly<Record<string, number>>,
  periodMs: number,
): FleetUsagePlanValues => {
  const rows = accounts
    .map((account): FleetUsagePlanValue => {
      const monthlyPriceUsd = Object.hasOwn(prices, account.accountId)
        ? (prices[account.accountId] ?? null)
        : null;
      return {
        ...account,
        monthlyPriceUsd,
        ratio: planValueRatio(account.valueMicros, monthlyPriceUsd, periodMs),
      };
    })
    .toSorted(
      (left, right) =>
        (right.valueMicros ?? -1) - (left.valueMicros ?? -1) ||
        left.accountId.localeCompare(right.accountId),
    );
  if (rows.length === 0 || rows.some((row) => row.monthlyPriceUsd === null)) {
    return { accounts: rows, total: null };
  }
  let monthlyPriceUsd = 0;
  let valueMicros: number | null = null;
  for (const row of rows) {
    monthlyPriceUsd += row.monthlyPriceUsd ?? 0;
    if (row.valueMicros !== null) valueMicros = (valueMicros ?? 0) + row.valueMicros;
  }
  return {
    accounts: rows,
    total: {
      monthlyPriceUsd,
      valueMicros,
      ratio: planValueRatio(valueMicros, monthlyPriceUsd, periodMs),
      partial: rows.some((row) => row.partial || row.valueMicros === null),
    },
  };
};
