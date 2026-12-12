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
      Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
        getInstance: () => Effect.undefined,
      }),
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
