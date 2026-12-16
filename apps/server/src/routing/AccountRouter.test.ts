import {
  AccountId,
  type AccountKind,
  type AccountRecord,
  accountInstanceId,
  ProviderDriverKind,
  type ServerProvider,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";

import {
  type AccountRouteInput,
  type PaceSamples,
  routeAccount,
  type ScheduleScores,
} from "./AccountRouter.ts";
import {
  classifyFailure,
  clearAuth,
  coolingUntil,
  cooldownDelayMs,
  noteFailure,
  noteSuccess,
} from "./AccountCooldowns.ts";

const NOW = Date.parse("2026-12-12T12:00:00Z");
const codex = ProviderDriverKind.make("codex");
const id = (n: number) => AccountId.make(`00000000-0000-4000-8000-00000000000${n}`);

const account = (n: number, overrides: Partial<AccountRecord> = {}): AccountRecord => ({
  id: id(n),
  kind: "codex" as AccountKind,
  label: `Account ${n}`,
  identity: {},
  state: "ready",
  scope: "fleet",
  enabled: true,
  order: n,
  weight: 1,
  credentialGeneration: 0,
  ...overrides,
});

const provider = (n: number, windows?: ServerProvider["usageLimits"]) =>
  ({
    instanceId: accountInstanceId(id(n)),
    driver: codex,
    enabled: true,
    installed: true,
    version: null,
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-12-12T12:00:00.000Z",
    models: [],
    slashCommands: [],
    skills: [],
    ...(windows === undefined ? {} : { usageLimits: windows }),
  }) as unknown as ServerProvider;

const window = (usedPercent: number, resetsAt: string) => ({
  checkedAt: "2026-12-12T12:00:00.000Z",
  windows: [{ id: "primary", kind: "session" as const, label: "5h", usedPercent, resetsAt }],
});

/** One usage reading taken `atMs` after NOW, for a window that resets `resetMs` after NOW. */
const paced = (n: number, usedPercent: number, atMs: number, resetMs: number) =>
  provider(n, {
    checkedAt: DateTime.formatIso(DateTime.makeUnsafe(NOW + atMs)),
    windows: [
      {
        id: "primary",
        kind: "session" as const,
        label: "5h",
        usedPercent,
        resetsAt: DateTime.formatIso(DateTime.makeUnsafe(NOW + resetMs)),
      },
    ],
  });

const route = (
  input: Partial<AccountRouteInput> & Pick<AccountRouteInput, "accounts" | "providers">,
  scores: ScheduleScores = new Map(),
  pace: PaceSamples = new Map(),
) =>
  routeAccount(
    {
      driver: codex,
      model: "gpt-5",
      schedule: "your_order",
      apiKeyFallback: false,
      now: NOW,
      coolingUntil: () => undefined,
      instanceEnabled: () => true,
      ...input,
    },
    scores,
    pace,
  );

describe("routeAccount", () => {
  const accounts = [account(1), account(2), account(3)];
  const providers = [provider(1), provider(2), provider(3)];

  it("Your order takes the lowest order and rotates among equal orders", () => {
    expect(route({ accounts, providers })?.accountId).toBe(id(1));
    const tied = [account(1, { order: 0 }), account(2, { order: 0 })];
    const scores: ScheduleScores = new Map();
    const picks = [0, 1, 2, 3].map(
      () => route({ accounts: tied, providers, schedule: "your_order" }, scores)?.accountId,
    );
    expect(picks).toEqual([id(1), id(2), id(1), id(2)]);
  });

  it("One at a time drains the first account in order", () => {
    const scores: ScheduleScores = new Map();
    const picks = [0, 1, 2].map(
      () => route({ accounts, providers, schedule: "one_at_a_time" }, scores)?.accountId,
    );
    expect(picks).toEqual([id(1), id(1), id(1)]);
  });

  it("Balanced spreads by weight times headroom", () => {
    const weighted = [account(1, { weight: 2 }), account(2, { weight: 1 })];
    const scores: ScheduleScores = new Map();
    const picks = [0, 1, 2].map(
      () => route({ accounts: weighted, providers, schedule: "balanced" }, scores)?.accountId,
    );
    expect(picks.filter((pick) => pick === id(1))).toHaveLength(2);
    const lowHeadroom = [provider(1, window(90, "2026-12-12T13:00:00Z")), provider(2)];
    const even = [account(1), account(2)];
    const balanced = new Map();
    const spread = [0, 1, 2, 3, 4].map(
      () =>
        route({ accounts: even, providers: lowHeadroom, schedule: "balanced" }, balanced)
          ?.accountId,
    );
    expect(spread.filter((pick) => pick === id(2)).length).toBeGreaterThan(3);
  });

  it("Expiring soonest spends the allowance that resets first", () => {
    const expiring = [
      provider(1, window(10, "2026-12-14T12:00:00Z")),
      provider(2, window(10, "2026-12-12T15:00:00Z")),
      provider(3),
    ];
    expect(route({ accounts, providers: expiring, schedule: "expiring_soonest" })?.accountId).toBe(
      id(2),
    );
  });

  it("Save for later paces plans by measured burn before API keys", () => {
    // Noli's routing.rs `save_for_later_paces_plans_by_measured_burn_before_api_keys`.
    const mixed = [account(1), account(2, { kind: "codex-api-key" }), account(3)];
    const scores: ScheduleScores = new Map();
    const pace: PaceSamples = new Map();
    const pick = (
      at: number,
      used: readonly [number, number],
      options: Partial<AccountRouteInput> = {},
    ) =>
      route(
        {
          accounts: mixed,
          providers: [paced(1, used[0], at, 101_000), provider(2), paced(3, used[1], at, 101_000)],
          schedule: "save_for_later",
          apiKeyFallback: true,
          now: NOW + at,
          ...options,
        },
        scores,
        pace,
      );
    expect(pick(1_000, [10, 10])?.accountId).not.toBe(id(2));
    expect(pick(11_000, [11, 50])?.accountId).toBe(id(1));
    expect(pick(21_000, [50, 51])?.accountId).toBe(id(3));
    // Over pace is not exhausted: plans still beat the API key.
    const overPace = [0, 1, 2, 3, 4, 5].map(() => pick(31_000, [90, 90])?.accountId);
    expect(overPace).not.toContain(id(2));
    expect(
      pick(31_000, [90, 90], {
        coolingUntil: (accountId: AccountId) => (accountId === id(2) ? undefined : NOW + 50_000),
      }),
    ).toMatchObject({ accountId: id(2), reason: "api_key_failover" });
  });

  it("Save for later counts an unknown rate, a moved reset or a stale reading as over pace", () => {
    const pair = [account(1), account(2)];
    const scores: ScheduleScores = new Map();
    const pace: PaceSamples = new Map();
    const reset = 3_600_000;
    const pick = (now: number, providers: ReadonlyArray<ServerProvider>) =>
      route({ accounts: pair, providers, schedule: "save_for_later", now: NOW + now }, scores, pace)
        ?.accountId;
    pick(0, [provider(1), paced(2, 50, 0, reset)]);
    // Account 1's first reading gives no rate yet, so the measured account leads despite less room.
    const measured = [paced(1, 10, 60_000, reset), paced(2, 50, 60_000, reset)];
    expect([0, 1, 2].map(() => pick(60_000, measured))).toEqual([id(2), id(2), id(2)]);
    // A new reset starts a new window, so account 2's rate is unknown again.
    expect(
      pick(120_000, [paced(1, 10, 120_000, reset), paced(2, 50, 120_000, reset + 1_000)]),
    ).toBe(id(1));
    // Account 1's last reading is over 15 minutes old.
    expect(
      pick(1_100_000, [paced(1, 10, 120_000, reset), paced(2, 50, 1_100_000, reset + 1_000)]),
    ).toBe(id(2));
  });

  it("Lowest cost uses plans first, under pace before over, then the first API key", () => {
    // Noli's routing.rs `lowest_cost_uses_plans_first_then_card_prices`, with key order for price.
    const plan = account(1);
    const dear = account(2, { kind: "codex-api-key", order: 9 });
    const cheap = account(3, { kind: "codex-api-key", order: 2 });
    const overPacePlan = account(4);
    const scores: ScheduleScores = new Map();
    const pace: PaceSamples = new Map();
    const pick = (options: Partial<AccountRouteInput> & Pick<AccountRouteInput, "providers">) =>
      route(
        {
          accounts: [plan, dear, cheap, overPacePlan],
          schedule: "lowest_cost",
          apiKeyFallback: true,
          ...options,
        },
        scores,
        pace,
      );
    const keys = [provider(2), provider(3)];
    pick({ providers: [paced(1, 10, 1_000, 101_000), ...keys, provider(4)], now: NOW + 1_000 });
    // Account 1 burns slowly enough to last to its reset; account 4 has no reading, so it is over pace.
    const underPace = [0, 1, 2].map(
      () =>
        pick({
          providers: [paced(1, 11, 11_000, 101_000), ...keys, provider(4)],
          now: NOW + 11_000,
        })?.accountId,
    );
    expect(underPace).toEqual([id(1), id(1), id(1)]);
    // A plan over pace still beats a paid key.
    const limited = provider(1, window(100, "2026-12-12T13:00:00Z"));
    const overPace = [0, 1, 2, 3, 4, 5].map(
      () => pick({ providers: [limited, ...keys, provider(4)] })?.accountId,
    );
    expect(overPace).toEqual(Array(6).fill(id(4)));
    // Plans used up: the first key by order takes every turn, never rotating.
    const spent = provider(4, window(100, "2026-12-12T13:00:00Z"));
    const onKeys = [0, 1, 2, 3, 4, 5].map(() => pick({ providers: [limited, ...keys, spent] }));
    for (const decision of onKeys) {
      expect(decision).toMatchObject({ accountId: id(3), reason: "api_key_failover" });
    }
    // A thread already on the dearer key keeps it while keys lead.
    expect(
      pick({ providers: [limited, ...keys, spent], lastInstanceId: accountInstanceId(id(2)) }),
    ).toMatchObject({ accountId: id(2), reason: "kept_last_account" });
    // Off, keys never serve while a plan exists: the turn waits for the first plan's reset.
    expect(pick({ providers: [limited, ...keys, spent], apiKeyFallback: false })).toMatchObject({
      accountId: id(1),
      reason: "soonest_available",
    });
  });

  it("Lowest cost breaks equal key orders on account id", () => {
    const keys = [
      account(2, { kind: "codex-api-key", order: 0 }),
      account(1, { kind: "codex-api-key", order: 0 }),
    ];
    const scores: ScheduleScores = new Map();
    const picks = [0, 1, 2].map(
      () =>
        route(
          { accounts: keys, providers: [provider(1), provider(2)], schedule: "lowest_cost" },
          scores,
        )?.accountId,
    );
    expect(picks).toEqual([id(1), id(1), id(1)]);
  });

  it("skips a disabled or cooling account and says why", () => {
    const decision = route({
      accounts: [account(1, { enabled: false }), account(2), account(3)],
      providers,
      coolingUntil: (accountId) => (accountId === id(2) ? NOW + 60_000 : undefined),
    });
    expect(decision?.accountId).toBe(id(3));
    expect(decision?.skipped).toEqual([
      { accountId: id(1), reason: "disabled" },
      { accountId: id(2), reason: "cooling_down" },
    ]);
  });

  it("keeps the thread's last account while it leads, and returns to it once eligible", () => {
    const last = accountInstanceId(id(2));
    expect(route({ accounts, providers, lastInstanceId: last })?.reason).toBe("kept_last_account");
    const cooling = (until: number) => (accountId: AccountId) =>
      accountId === id(2) ? until : undefined;
    expect(
      route({ accounts, providers, lastInstanceId: last, coolingUntil: cooling(NOW + 1_000) })
        ?.accountId,
    ).toBe(id(1));
    // The cooldown has ended: the thread goes back to its own account.
    expect(route({ accounts, providers, lastInstanceId: last, now: NOW + 2_000 })?.accountId).toBe(
      id(2),
    );
  });

  it("uses API keys only as failover, and only when the setting allows it", () => {
    const mixed = [account(1), account(2, { kind: "codex-api-key" })];
    const limited = [provider(1, window(100, "2026-12-12T13:00:00Z")), provider(2)];
    expect(route({ accounts: mixed, providers })?.accountId).toBe(id(1));
    const withheld = route({ accounts: mixed, providers: limited });
    expect(withheld?.reason).toBe("soonest_available");
    expect(withheld?.accountId).toBe(id(1));
    const failover = route({ accounts: mixed, providers: limited, apiKeyFallback: true });
    expect(failover).toMatchObject({ accountId: id(2), reason: "api_key_failover" });
    // A thread on the key goes back to a subscription as soon as one can serve.
    expect(
      route({
        accounts: mixed,
        providers,
        apiKeyFallback: true,
        lastInstanceId: accountInstanceId(id(2)),
      })?.accountId,
    ).toBe(id(1));
  });

  it("reports no account when none is signed in", () => {
    expect(route({ accounts: [account(1, { state: "needs_sign_in" })], providers })).toBe(
      undefined,
    );
  });
});

describe("cooldowns", () => {
  const failure = (overrides: object) => ({
    class: "provider_error" as const,
    message: "failed",
    code: null,
    retryable: null,
    ...overrides,
  });

  it("lasts as Noli's table says", () => {
    expect(cooldownDelayMs("rate_limited", 0, NOW)).toBe(1_000);
    expect(cooldownDelayMs("rate_limited", 3, NOW)).toBe(8_000);
    expect(cooldownDelayMs("rate_limited", 20, NOW)).toBe(30 * 60_000);
    expect(cooldownDelayMs("usage_limit", 0, NOW, NOW + 3_600_000)).toBe(3_600_000);
    expect(cooldownDelayMs("usage_limit", 2, NOW)).toBe(4_000);
    expect(cooldownDelayMs("auth", 0, NOW)).toBe(30 * 60_000);
    expect(cooldownDelayMs("forbidden", 0, NOW)).toBe(30 * 60_000);
    expect(cooldownDelayMs("not_found", 0, NOW)).toBe(12 * 3_600_000);
    expect(cooldownDelayMs("overloaded", 0, NOW)).toBe(60_000);
    expect(cooldownDelayMs("transient", 0, NOW)).toBe(60_000);
    // A reported reset outlasts the cause's delay, and counts for at least 10 seconds.
    expect(cooldownDelayMs("rate_limited", 0, NOW, NOW + 120_000)).toBe(120_000);
    expect(cooldownDelayMs("rate_limited", 0, NOW, NOW + 2_000)).toBe(10_000);
  });

  it("cools by the reason the adapter gave, not the class", () => {
    const cause = (overrides: object) => classifyFailure(failure(overrides))?.cause;
    expect(cause({ class: "permission_error", reason: "auth" })).toBe("auth");
    expect(cause({ reason: "forbidden" })).toBe("forbidden");
    expect(cause({ retryable: true, reason: "overloaded" })).toBe("overloaded");
    expect(cause({ class: "transport_error", reason: "transient" })).toBe("transient");
    expect(cause({ class: "usage_limit", reason: "rate_limited" })).toBe("rate_limited");
    expect(cause({ class: "usage_limit", reason: "usage_limit" })).toBe("usage_limit");
    // Claude's credit 400 is a provider error whose reason is a spent allowance.
    expect(cause({ code: "api_error_400", reason: "usage_limit" })).toBe("usage_limit");
    // Neither a refused request or prompt nor a reasonless stored failure cools the account.
    expect(cause({ class: "validation_error", reason: "validation" })).toBe(undefined);
    expect(cause({ class: "usage_limit", reason: "refused_prompt" })).toBe(undefined);
    expect(cause({ reason: "other" })).toBe(undefined);
    expect(cause({ class: "usage_limit", resetAt: "2026-12-15T00:00:00.000Z" })).toBe(undefined);
    expect(cause({ class: "permission_error" })).toBe(undefined);
  });

  it("cools the whole account only for credentials and account-wide allowances, as Noli does", () => {
    const scope = (overrides: object) => classifyFailure(failure(overrides))?.scope;
    expect(scope({ reason: "auth" })).toBe("account");
    expect(scope({ reason: "forbidden" })).toBe("account");
    expect(scope({ class: "usage_limit", reason: "usage_limit" })).toBe("account");
    expect(
      scope({ class: "usage_limit", reason: "usage_limit", usageLimitWindow: "five_hour" }),
    ).toBe("account");
    expect(
      scope({ class: "usage_limit", reason: "usage_limit", usageLimitWindow: "seven_day_opus" }),
    ).toBe("model");
    expect(
      scope({
        class: "usage_limit",
        reason: "usage_limit",
        usageLimitWindow: "antigravity_quota_group",
      }),
    ).toBe("model");
    expect(scope({ class: "usage_limit", reason: "rate_limited" })).toBe("model");
    expect(scope({ reason: "overloaded" })).toBe("model");
    expect(scope({ reason: "transient" })).toBe("model");
    expect(scope({ reason: "not_found" })).toBe("model");

    const table = new Map();
    noteFailure(table, id(1), "claude-opus-4", failure({ reason: "overloaded" }), NOW);
    expect(coolingUntil(table, id(1), "claude-opus-4", NOW)).toBe(NOW + 60_000);
    expect(coolingUntil(table, id(1), "claude-sonnet-4", NOW)).toBe(undefined);
    noteFailure(table, id(1), "claude-opus-4", failure({ reason: "auth" }), NOW);
    expect(coolingUntil(table, id(1), "claude-sonnet-4", NOW)).toBe(NOW + 30 * 60_000);
  });

  it("keeps a refused prompt's account eligible", () => {
    const table = new Map();
    noteFailure(
      table,
      id(1),
      "gemini-3-pro",
      failure({ class: "provider_error", code: "RESOURCE_EXHAUSTED", reason: "refused_prompt" }),
      NOW,
    );
    expect(coolingUntil(table, id(1), "gemini-3-pro", NOW)).toBe(undefined);
    noteFailure(
      table,
      id(1),
      "gemini-3-pro",
      failure({
        class: "usage_limit",
        code: "RESOURCE_EXHAUSTED",
        reason: "usage_limit",
        resetAt: "2026-12-12T13:00:00.000Z",
      }),
      NOW,
    );
    expect(coolingUntil(table, id(1), "gemini-3-pro", NOW)).toBe(NOW + 3_600_000);

    // A spent Antigravity quota group cools that model, and Claude, metered apart, succeeding on
    // the same account does not lift it.
    const groups = new Map();
    noteFailure(
      groups,
      id(1),
      "gemini-3-pro",
      failure({
        class: "usage_limit",
        code: "RESOURCE_EXHAUSTED",
        reason: "usage_limit",
        resetAt: "2026-12-14T19:26:13.000Z",
        usageLimitWindow: "antigravity_quota_group",
      }),
      NOW,
    );
    noteSuccess(groups, id(1), "claude-sonnet-4");
    expect(coolingUntil(groups, id(1), "gemini-3-pro", NOW)).toBe(
      Date.parse("2026-12-14T19:26:13.000Z"),
    );
  });

  it("cools only the model a weekly model bucket names", () => {
    const table = new Map();
    noteFailure(
      table,
      id(1),
      "claude-opus-4",
      failure({
        class: "usage_limit",
        reason: "usage_limit",
        resetAt: "2026-12-15T00:00:00.000Z",
        usageLimitWindow: "seven_day_opus",
      }),
      NOW,
    );
    expect(coolingUntil(table, id(1), "claude-opus-4", NOW)).toBe(
      Date.parse("2026-12-15T00:00:00.000Z"),
    );
    expect(coolingUntil(table, id(1), "claude-sonnet-4", NOW)).toBe(undefined);
    noteFailure(
      table,
      id(1),
      "claude-sonnet-4",
      failure({ class: "usage_limit", reason: "usage_limit", usageLimitWindow: "five_hour" }),
      NOW,
    );
    // The 5-hour window limits the whole account.
    expect(coolingUntil(table, id(1), "claude-sonnet-4", NOW)).toBe(NOW + 1_000);
    expect(coolingUntil(table, id(1), "claude-haiku-4", NOW)).toBe(NOW + 1_000);
    noteSuccess(table, id(1), "claude-sonnet-4");
    expect(coolingUntil(table, id(1), "claude-sonnet-4", NOW)).toBe(undefined);
    expect(coolingUntil(table, id(1), "claude-opus-4", NOW)).not.toBe(undefined);
  });

  it("a new credential lifts a refused sign-in but not the account's usage limit", () => {
    const table = new Map();
    noteFailure(table, id(1), "gemini-3-pro", failure({ reason: "auth" }), NOW);
    clearAuth(table, id(1));
    expect(coolingUntil(table, id(1), "gemini-3-pro", NOW)).toBe(undefined);

    noteFailure(
      table,
      id(1),
      "gemini-3-pro",
      failure({ class: "usage_limit", reason: "usage_limit" }),
      NOW,
    );
    noteFailure(table, id(1), "gemini-3-pro", failure({ reason: "auth" }), NOW);
    clearAuth(table, id(1));
    expect(coolingUntil(table, id(1), "gemini-3-pro", NOW)).not.toBe(undefined);
  });
});
