import {
  type AccountRecord,
  AccountId,
  accountInstanceId,
  DEFAULT_SERVER_SETTINGS,
  ProjectId,
  ProviderDriverKind,
  ProviderInstanceId,
  SecretProviderId,
  SecretProviderKind,
  type ServerSettings,
} from "@noli/contracts";
import { it as effectIt } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import { describe, expect, it } from "vite-plus/test";
import * as AccountStore from "../accounts/AccountStore.ts";
import { ServerSettingsService } from "../serverSettings.ts";
import {
  deriveProviderInstanceConfigMap,
  layerSettingsWatcher,
} from "./ProviderInstanceRegistryHydration.ts";
import { ProviderInstanceRegistryMutator } from "./ProviderInstanceRegistryMutator.ts";

const projectId = ProjectId.make("project-a");
const instanceId = ProviderInstanceId.make("acp_work");
const acp = ProviderDriverKind.make("localAcp");
const codex = ProviderDriverKind.make("codex");

function settingsWith(overrides: Partial<ServerSettings>): ServerSettings {
  return { ...DEFAULT_SERVER_SETTINGS, ...overrides };
}

const account = (overrides: Partial<AccountRecord> & Pick<AccountRecord, "id">): AccountRecord => ({
  kind: "codex",
  label: "work@example.com",
  identity: { email: "work@example.com" },
  state: "ready",
  scope: "fleet",
  enabled: true,
  order: 0,
  weight: 1,
  credentialGeneration: 1,
  ...overrides,
});

const workId = AccountId.make("6f1d3c2b-8a4e-4f5d-9c7b-0e1a2b3c4d5e");
const homeId = AccountId.make("a9b8c7d6-e5f4-4a3b-8c2d-1e0f9a8b7c6d");

describe("deriveProviderInstanceConfigMap", () => {
  it("turns a machine-disabled instance on when a project enables it", () => {
    const settings = settingsWith({
      providerInstances: {
        [instanceId]: { driver: acp, enabled: false },
      },
      projectSettingsOverrides: {
        [projectId]: { providerInstances: { [instanceId]: { enabled: true } } },
      },
    });

    const merged = deriveProviderInstanceConfigMap(settings, []);

    expect(merged[instanceId]).toEqual({ driver: acp, enabled: true });
  });

  it("ignores a project override that disables an instance, leaving the machine's config in charge", () => {
    const settings = settingsWith({
      providerInstances: {
        [instanceId]: { driver: acp, enabled: true },
      },
      projectSettingsOverrides: {
        [projectId]: { providerInstances: { [instanceId]: { enabled: false } } },
      },
    });

    const merged = deriveProviderInstanceConfigMap(settings, []);

    expect(merged[instanceId]).toBe(settings.providerInstances[instanceId]);
  });

  it("makes one harness instance per account, and none from settings or defaults", () => {
    const settings = settingsWith({
      providerInstances: {
        [ProviderInstanceId.make("codex_personal")]: { driver: codex },
        [instanceId]: { driver: acp },
      },
    });

    const merged = deriveProviderInstanceConfigMap(settings, [
      account({ id: workId }),
      account({ id: homeId, kind: "claude", label: "Home", state: "needs_sign_in" }),
    ]);

    expect(Object.keys(merged).toSorted()).toEqual(
      [accountInstanceId(workId), accountInstanceId(homeId), instanceId].toSorted(),
    );
    expect(merged[accountInstanceId(workId)]).toEqual({
      driver: codex,
      displayName: "work@example.com",
      enabled: true,
    });
    expect(merged[accountInstanceId(homeId)]?.driver).toBe("claudeAgent");
  });

  it("makes no instance for a disabled, withdrawn or forge account", () => {
    const merged = deriveProviderInstanceConfigMap(settingsWith({}), [
      account({ id: workId, state: "disabled" }),
      account({ id: homeId, state: "withdrawn" }),
      account({ id: AccountId.make("11111111-2222-4333-8444-555555555555"), kind: "github" }),
    ]);

    expect(merged).toEqual({});
  });

  it("keeps an account's driver options and turns it off with the account", () => {
    const id = accountInstanceId(workId);
    const settings = settingsWith({
      providerInstances: {
        [id]: {
          driver: codex,
          accentColor: "#ff0000",
          config: { enabled: false, launchArgs: "-x" },
        },
      },
    });

    expect(deriveProviderInstanceConfigMap(settings, [account({ id: workId })])[id]).toEqual({
      driver: codex,
      accentColor: "#ff0000",
      displayName: "work@example.com",
      enabled: true,
      config: { enabled: true, launchArgs: "-x" },
    });
    expect(
      deriveProviderInstanceConfigMap(settings, [account({ id: workId, enabled: false })])[id]
        ?.enabled,
    ).toBe(false);
  });

  it("runs an Antigravity API-key account on the driver's API-key method, without its key", () => {
    const merged = deriveProviderInstanceConfigMap(settingsWith({}), [
      account({ id: workId, kind: "antigravity-api-key", label: "Gemini key" }),
    ]);

    expect(merged[accountInstanceId(workId)]).toEqual({
      driver: "antigravity",
      displayName: "Gemini key",
      enabled: true,
      config: { authMethod: "gemini-api-key" },
    });
  });

  it("runs a ready Claude or Codex API-key account, and none waiting for a key that never came", () => {
    const waitingId = AccountId.make("11111111-2222-4333-8444-555555555555");
    const merged = deriveProviderInstanceConfigMap(settingsWith({}), [
      account({ id: workId, kind: "claude-api-key", label: "Anthropic key" }),
      account({ id: homeId, kind: "codex-api-key", label: "OpenAI key" }),
      account({ id: waitingId, kind: "claude-api-key", state: "needs_sign_in" }),
    ]);

    expect(merged[accountInstanceId(workId)]).toEqual({
      driver: "claudeAgent",
      displayName: "Anthropic key",
      enabled: true,
    });
    expect(merged[accountInstanceId(homeId)]?.driver).toBe("codex");
    expect(merged[accountInstanceId(waitingId)]).toBeUndefined();
  });

  describe("custom endpoint accounts", () => {
    const opencode = ProviderDriverKind.make("opencode");
    const workEndpoint = {
      api: "openaiCompatible",
      baseUrl: "https://llm.example.test/v1",
      models: ["qwen-coder"],
    } as const;
    const homeEndpoint = { ...workEndpoint, baseUrl: "http://127.0.0.1:1234/v1" };
    const settings = settingsWith({
      providerInstances: {
        [ProviderInstanceId.make("opencode")]: {
          driver: opencode,
          config: { binaryPath: "/opt/opencode", serverUrl: "http://127.0.0.1:4096" },
        },
      },
    });
    const accounts = [
      account({ id: workId, kind: "opencode-api-key", label: "Work", endpoint: workEndpoint }),
      account({ id: homeId, kind: "opencode-api-key", label: "Home", endpoint: homeEndpoint }),
    ];

    it("each run their own instance pinned to their endpoint, with no settings-made OpenCode", () => {
      const merged = deriveProviderInstanceConfigMap(settings, accounts);

      expect(merged).toEqual({
        [accountInstanceId(workId)]: {
          driver: opencode,
          displayName: "Work",
          enabled: true,
          config: { endpoint: workEndpoint },
        },
        [accountInstanceId(homeId)]: {
          driver: opencode,
          displayName: "Home",
          enabled: true,
          config: { endpoint: homeEndpoint },
        },
      });
    });

    it("hold no instance while OpenCode is not a qualified harness", () => {
      expect(
        deriveProviderInstanceConfigMap(settings, accounts, (driver) => driver !== opencode),
      ).toEqual({});
    });
  });

  it("keeps a thread's selection on the same instance when the account is renamed", () => {
    const selection = { instanceId: accountInstanceId(workId), model: "gpt-5" };
    const renamed = deriveProviderInstanceConfigMap(settingsWith({}), [
      account({ id: workId, label: "Work (renamed)" }),
    ]);

    expect(renamed[selection.instanceId]?.displayName).toBe("Work (renamed)");
  });
});

describe("accountInstanceId", () => {
  it("is the same for the same account and fits instance and fleet identifiers", () => {
    const id = accountInstanceId(workId);

    expect(id).toBe(accountInstanceId(AccountId.make(String(workId))));
    expect(ProviderInstanceId.make(id)).toBe(id);
    expect(id.length).toBeLessThanOrEqual(64);
    expect(id).toMatch(/^[a-zA-Z][a-zA-Z0-9_-]*$/);
    expect(id).toMatch(/^[A-Za-z0-9._-]{1,256}$/);
  });
});

describe("layerSettingsWatcher", () => {
  const provider = (label: string) => ({
    [SecretProviderId.make("personal")]: {
      kind: SecretProviderKind.make("one_password"),
      label,
      config: { account: "my" },
    },
  });

  const watch = (initial: ServerSettings | undefined) =>
    Effect.gen(function* () {
      const changes = yield* Queue.unbounded<ServerSettings>();
      const reconciled = yield* Queue.unbounded<void>();
      let reloads = 0;
      const mutator = Layer.succeed(ProviderInstanceRegistryMutator, {
        reconcile: () => Queue.offer(reconciled, undefined),
        reloadSecrets: () => Effect.sync(() => void reloads++),
        rebuild: () => Effect.void,
        applySecret: () => Effect.succeed([]),
      });
      // No accounts, and none change: the watcher reads only the list and its changes.
      const unreached = () => Effect.die("the settings watcher never edits accounts");
      const accounts = Layer.succeed(
        AccountStore.AccountStore,
        AccountStore.AccountStore.of({
          list: Effect.succeed([]),
          changes: Stream.empty,
          add: unreached,
          update: unreached,
          remove: unreached,
          reportSignIn: unreached,
          noteCredentialReplaced: unreached,
          apiKey: unreached,
        }),
      );
      yield* Layer.build(
        layerSettingsWatcher(Stream.fromQueue(changes), initial).pipe(
          Layer.provide(Layer.merge(mutator, accounts)),
        ),
      );
      return {
        reloads: () => reloads,
        // Changes run one at a time, so the repeat's reconcile means the first one's reload decision is done.
        change: (settings: ServerSettings) =>
          Queue.offerAll(changes, [settings, settings]).pipe(
            Effect.andThen(Queue.take(reconciled)),
            Effect.andThen(Queue.take(reconciled)),
          ),
      };
    });

  effectIt.effect(
    "retries unreadable secrets when a secret provider changes, not when it is renamed",
    () =>
      Effect.gen(function* () {
        const settings = yield* ServerSettingsService;
        const { reloads, change } = yield* watch(yield* settings.getSettings);

        yield* change(yield* settings.updateSettings({ secretProviders: provider("Personal") }));
        expect(reloads()).toBe(1);

        // A label is not read by any vault, so renaming a provider retries nothing.
        yield* change(yield* settings.updateSettings({ secretProviders: provider("Renamed") }));
        expect(reloads()).toBe(1);
      }).pipe(Effect.scoped, Effect.provide(ServerSettingsService.layerTest())),
  );
});
