import {
  AccountId,
  type AccountKind,
  type AccountRecord,
  accountInstanceId,
  ProviderDriverKind,
  type ServerProvider,
} from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import { type AccountRouteInput, routeAccount, type ScheduleScores } from "./AccountRouter.ts";
import {
  classifyFailure,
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

const provider = (n: number, windows: ServerProvider["usageLimits"] = undefined) =>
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

const route = (
  input: Partial<AccountRouteInput> & Pick<AccountRouteInput, "accounts" | "providers">,
  scores: ScheduleScores = new Map(),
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
    expect(cooldownDelayMs("quota_exhausted", 0, NOW, NOW + 3_600_000)).toBe(3_600_000);
    expect(cooldownDelayMs("auth", 0, NOW)).toBe(30 * 60_000);
    expect(cooldownDelayMs("not_found", 0, NOW)).toBe(12 * 3_600_000);
    expect(cooldownDelayMs("overloaded", 0, NOW)).toBe(60_000);
  });

  it("classifies only what the adapters report", () => {
    expect(classifyFailure(failure({ class: "permission_error" }))?.cause).toBe("auth");
    expect(classifyFailure(failure({ retryable: true }))?.cause).toBe("overloaded");
    expect(classifyFailure(failure({ class: "validation_error" }))).toBe(undefined);
    expect(classifyFailure(failure({ class: "usage_limit" }))?.cause).toBe("rate_limited");
  });

  it("cools only the model a weekly model bucket names", () => {
    const table = new Map();
    noteFailure(
      table,
      id(1),
      "claude-opus-4",
      failure({
        class: "usage_limit",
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
      failure({ class: "usage_limit", usageLimitWindow: "five_hour" }),
      NOW,
    );
    expect(coolingUntil(table, id(1), "claude-sonnet-4", NOW)).toBe(NOW + 1_000);
    noteSuccess(table, id(1), "claude-sonnet-4");
    expect(coolingUntil(table, id(1), "claude-sonnet-4", NOW)).toBe(undefined);
    expect(coolingUntil(table, id(1), "claude-opus-4", NOW)).not.toBe(undefined);
  });
});
