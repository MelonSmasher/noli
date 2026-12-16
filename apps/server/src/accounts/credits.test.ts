import { describe, expect, it } from "vite-plus/test";

import { claudeExtraUsageCredits, codexCredits } from "./credits.ts";

const observedAt = "2026-12-12T10:00:00.000Z";

describe("codexCredits", () => {
  it("leaves an unreported balance unknown rather than zero", () => {
    expect(codexCredits({ credits: { hasCredits: true, unlimited: false } }, observedAt)).toEqual({
      credits: [{ label: "Credits", unit: "credits", unlimited: false, enabled: true, observedAt }],
    });
    expect(
      codexCredits(
        { credits: { balance: "not a number", hasCredits: true, unlimited: false } },
        observedAt,
      ).credits?.[0],
    ).not.toHaveProperty("balance");
  });

  it("keeps a reported zero balance as zero", () => {
    expect(
      codexCredits({ credits: { balance: "0", hasCredits: true, unlimited: false } }, observedAt)
        .credits?.[0]?.balance,
    ).toBe(0);
    expect(
      codexCredits(
        { credits: { balance: "17.25", hasCredits: true, unlimited: false } },
        observedAt,
      ).credits?.[0]?.balance,
    ).toBe(17.25);
  });

  it("reports credits without a balance as disabled when the account has none", () => {
    expect(
      codexCredits(
        { planType: "plus", credits: { balance: null, hasCredits: false, unlimited: false } },
        observedAt,
      ),
    ).toEqual({
      credits: [
        { label: "Credits", unit: "credits", unlimited: false, enabled: false, observedAt },
      ],
    });
  });

  it("adds nothing when the snapshot carries no credits", () => {
    expect(codexCredits({ planType: "plus", credits: null }, observedAt)).toEqual({});
  });
});

describe("claudeExtraUsageCredits", () => {
  it("keeps the extra usage amount and currency in major units", () => {
    expect(
      claudeExtraUsageCredits(
        {
          is_enabled: true,
          used_credits: 4_631,
          monthly_limit: 50_000,
          utilization: 9.262,
          currency: "EUR",
          decimal_places: 2,
        },
        observedAt,
      ),
    ).toEqual({
      credits: [
        {
          label: "Extra usage",
          used: 46.31,
          limit: 500,
          unit: "EUR",
          enabled: true,
          observedAt,
        },
      ],
    });
  });

  it("keeps unknown amounts unknown and a zero limit as zero", () => {
    expect(
      claudeExtraUsageCredits(
        { is_enabled: true, used_credits: null, monthly_limit: 0, utilization: null },
        observedAt,
      ),
    ).toEqual({
      credits: [{ label: "Extra usage", limit: 0, unit: "credits", enabled: true, observedAt }],
    });
    expect(claudeExtraUsageCredits(null, observedAt)).toEqual({});
  });
});
