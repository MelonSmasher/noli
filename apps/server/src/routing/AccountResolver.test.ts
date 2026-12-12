import {
  AccountId,
  type AccountRecord,
  accountInstanceId,
  ProviderDriverKind,
  ProviderInstanceId,
  type ServerProvider,
} from "@noli/contracts";
import { it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import { expect } from "vite-plus/test";

import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as AccountResolver from "./AccountResolver.ts";
import * as AccountResolverTestkit from "./AccountResolver.testkit.ts";
import { withAnyAccountProviders } from "./anyAccountProviders.ts";

const signedIn = AccountId.make("00000000-0000-4000-8000-000000000001");
const signedOut = AccountId.make("00000000-0000-4000-8000-000000000002");
const codex = ProviderDriverKind.make("codex");

const account = (id: AccountId, state: AccountRecord["state"], order: number): AccountRecord => ({
  id,
  kind: "codex",
  label: "Codex",
  identity: {},
  state,
  scope: "fleet",
  enabled: true,
  order,
  weight: 1,
  credentialGeneration: 0,
});

const snapshot = (id: AccountId) =>
  ({
    instanceId: accountInstanceId(id),
    driver: codex,
    enabled: true,
    installed: true,
    version: null,
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-12-12T12:00:00.000Z",
    models: [{ slug: "gpt-5", name: "GPT-5" }],
    slashCommands: [],
    skills: [],
  }) as unknown as ServerProvider;

const providers = [snapshot(signedIn), snapshot(signedOut)];

const layer = AccountResolver.layer.pipe(
  Layer.provide(
    Layer.mergeAll(
      AccountResolverTestkit.layerAccounts(
        [account(signedOut, "needs_sign_in", 0), account(signedIn, "ready", 1)],
        providers,
      ),
      ServerSettings.layerTest({}),
      ProviderInstanceRegistry.layerEmpty,
    ),
  ),
);

it.layer(layer)("AccountResolver", (it) => {
  it.effect("maps the text-generation default `codex` to the signed-in Codex account", () =>
    Effect.gen(function* () {
      const resolver = yield* AccountResolver.AccountResolver;
      const resolved = yield* resolver.resolve({
        selection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5" },
        projectId: null,
      });
      expect(resolved.selection.instanceId).toBe(accountInstanceId(signedIn));
      expect(resolved.route).toEqual({
        requestedInstanceId: "codex",
        accountId: signedIn,
        schedule: "your_order",
        reason: "schedule",
        skipped: [{ accountId: signedOut, reason: "not_ready" }],
      });
    }),
  );

  it.effect("passes a pinned account through without a route", () =>
    Effect.gen(function* () {
      const selection = { instanceId: accountInstanceId(signedIn), model: "gpt-5" };
      const resolved = yield* (yield* AccountResolver.AccountResolver).resolve({
        selection,
        projectId: null,
      });
      expect(resolved).toEqual({ selection });
    }),
  );

  it.effect("treats an excluded account as cooling, before any cooldown is recorded", () =>
    Effect.gen(function* () {
      const resolved = yield* (yield* AccountResolver.AccountResolver).resolve({
        selection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5" },
        projectId: null,
        excludeAccountIds: [signedIn],
      });
      // The only ready account is out, so the router can name it only as what frees up first.
      expect(resolved.route?.reason).toBe("soonest_available");
    }),
  );

  it.effect("fails when the harness has no account that can sign in", () =>
    Effect.gen(function* () {
      const failure = yield* Effect.flip(
        (yield* AccountResolver.AccountResolver).resolve({
          selection: { instanceId: ProviderInstanceId.make("claudeAgent"), model: "opus" },
          projectId: null,
        }),
      );
      expect(failure._tag).toBe("AccountRouteUnavailableError");
    }),
  );

  it.effect("refuses a turn pinned to an account that needs a new sign-in", () =>
    Effect.gen(function* () {
      const failure = yield* Effect.flip(
        (yield* AccountResolver.AccountResolver).resolve({
          selection: { instanceId: accountInstanceId(signedOut), model: "gpt-5" },
          projectId: null,
        }),
      );
      expect(failure).toBeInstanceOf(AccountResolver.AccountPinUnavailableError);
      expect(failure.message).toBe(
        "Codex needs a new sign-in. Sign in again in Settings → Providers, or pick Any Codex account.",
      );
    }),
  );
});

const turnedOff = AccountId.make("00000000-0000-4000-8000-000000000003");

it.layer(
  AccountResolver.layer.pipe(
    Layer.provide(
      Layer.mergeAll(
        AccountResolverTestkit.layerAccounts(
          [{ ...account(turnedOff, "ready", 0), enabled: false }, account(signedIn, "ready", 1)],
          [snapshot(turnedOff), snapshot(signedIn)],
        ),
        ServerSettings.layerTest({}),
        ProviderInstanceRegistry.layerEmpty,
      ),
    ),
  ),
)("AccountResolver with an account turned off", (it) => {
  it.effect("routes any account past it, even when the thread last ran on it", () =>
    Effect.gen(function* () {
      const resolved = yield* (yield* AccountResolver.AccountResolver).resolve({
        selection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5" },
        projectId: null,
        lastInstanceId: accountInstanceId(turnedOff),
      });
      expect(resolved.selection.instanceId).toBe(accountInstanceId(signedIn));
      expect(resolved.route?.skipped).toEqual([{ accountId: turnedOff, reason: "disabled" }]);
    }),
  );

  it.effect("refuses a turn pinned to it, naming the account and the way out", () =>
    Effect.gen(function* () {
      const failure = yield* Effect.flip(
        (yield* AccountResolver.AccountResolver).resolve({
          selection: { instanceId: accountInstanceId(turnedOff), model: "gpt-5" },
          projectId: null,
        }),
      );
      expect(failure).toMatchObject({
        _tag: "AccountPinUnavailableError",
        accountId: turnedOff,
        state: "turned_off",
      });
      expect(failure.message).toBe(
        "Codex is turned off. Turn it back on in Settings → Providers, or pick Any Codex account.",
      );
    }),
  );
});

it('offers one "Any Codex account" instance with the accounts\' models', () => {
  const listed = withAnyAccountProviders(providers);
  expect(listed[0]).toMatchObject({
    instanceId: "codex",
    displayName: "Any Codex account",
    enabled: true,
  });
  expect(listed[0]?.models.map((model) => model.slug)).toEqual(["gpt-5"]);
  expect(withAnyAccountProviders([])).toEqual([]);
});
