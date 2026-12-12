import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { AcpOperationError, ProviderInstanceId } from "@noli/contracts";
import * as IdAllocator from "@noli/provider-core/server/IdAllocator";
import * as McpProviderSessions from "@noli/provider-core/server/McpProviderSessions";
import * as ProviderEventLoggers from "@noli/provider-core/server/ProviderEventLoggers";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as TestProviderHost from "../TestProviderHost.ts";
import { LocalAcpSettings } from "@noli/provider-core/localAcp/settings";
import {
  LocalAcpDriver,
  applyLocalAcpLiveConfiguration,
  buildLocalAcpSnapshot,
} from "./server/driver.ts";
import { normalizeLocalAcpLiveConfiguration } from "./server/probe.ts";

const decodeSettings = Schema.decodeSync(LocalAcpSettings);
const identity = {
  instanceId: ProviderInstanceId.make("localAcp_test"),
  displayName: "Test ACP",
  accentColor: undefined,
  continuationKey: "localAcp:instance:localAcp_test",
};
const settings = decodeSettings({ commandPath: "test-agent" });
const noSessionManagement = {
  canList: false,
  canLoad: false,
  canResume: false,
  canLogout: false,
  canDelete: false,
  canConfigureProviders: false,
} as const;

function providerWithModels(
  models: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
    readonly description: string | null;
  }>,
  currentModelId: string | null,
) {
  return buildLocalAcpSnapshot({
    ...identity,
    settings,
    checkedAt: "2026-08-13T10:00:00.000Z",
    inspection: { status: "ready" },
    probe: {
      probe: {
        instanceId: identity.instanceId,
        ready: true,
        authMethods: [],
        models,
        currentModelId,
        configOptions: [],
        sessionManagement: noSessionManagement,
      },
      slashCommands: [],
      skills: [],
    },
  });
}

describe("buildLocalAcpSnapshot", () => {
  it("keeps authentication unknown when an agent permits a discovery session before sign-in", () => {
    const snapshot = buildLocalAcpSnapshot({
      ...identity,
      settings,
      checkedAt: "2026-08-13T10:00:00.000Z",
      inspection: { status: "ready" },
      probe: {
        probe: {
          instanceId: identity.instanceId,
          ready: true,
          agentVersion: "1.2.3",
          authMethods: [{ id: "browser", name: "Browser", description: null, type: "agent" }],
          models: [],
          currentModelId: null,
          configOptions: [],
          sessionManagement: noSessionManagement,
        },
        slashCommands: [],
        skills: [],
      },
    });
    expect(snapshot).toMatchObject({
      driver: "localAcp",
      continuation: { groupKey: "localAcp:instance:localAcp_test" },
      installed: true,
      version: "1.2.3",
      status: "ready",
      auth: { status: "unknown" },
      setup: { canAuthenticate: true },
    });
    expect(
      applyLocalAcpLiveConfiguration(
        snapshot,
        { models: [], currentModelId: null, configOptions: [], modelsFromModelSelect: false },
        [],
      ).auth.status,
    ).toBe("unknown");
  });

  it("projects discovery without claiming authentication when no login methods are advertised", () => {
    const snapshot = buildLocalAcpSnapshot({
      ...identity,
      settings: decodeSettings({
        commandPath: "test-agent",
        customModels: [" custom-model ", "gpt-discovered"],
      }),
      checkedAt: "2026-08-13T10:00:00.000Z",
      inspection: { status: "ready" },
      probe: {
        probe: {
          instanceId: identity.instanceId,
          ready: true,
          authMethods: [],
          models: [{ id: "gpt-discovered", name: "GPT Discovered", description: null }],
          currentModelId: "gpt-discovered",
          configOptions: [],
          sessionManagement: noSessionManagement,
        },
        slashCommands: [{ name: "plan", description: "Create a plan", input: { hint: "topic" } }],
        skills: [{ name: "workspace-skill", path: "acp://skill/workspace-skill", enabled: true }],
      },
    });

    expect(snapshot.auth).toEqual({ status: "unknown", canLogout: false });
    expect(snapshot.message).toBeUndefined();
    expect(
      snapshot.models.map(({ slug, name, isCustom, isDefault }) => ({
        slug,
        name,
        isCustom,
        isDefault,
      })),
    ).toEqual([
      { slug: "gpt-discovered", name: "GPT Discovered", isCustom: false, isDefault: true },
      { slug: "custom-model", name: "custom-model", isCustom: true, isDefault: undefined },
    ]);
    expect(snapshot.slashCommands).toEqual([
      { name: "plan", description: "Create a plan", input: { hint: "topic" } },
    ]);
    expect(snapshot.skills).toEqual([
      { name: "workspace-skill", path: "acp://skill/workspace-skill", enabled: true },
    ]);
  });

  it("keeps a default model only when the agent advertises none", () => {
    const snapshot = providerWithModels([], null);
    expect(snapshot.models.map((model) => model.slug)).toEqual(["default"]);
    expect(snapshot.models[0]?.isDefault).toBe(true);
    // An agent that advertises models has no "default" model to select.
    expect(
      providerWithModels(
        [{ id: "scenario-a", name: "Scenario A", description: null }],
        null,
      ).models.map((model) => model.slug),
    ).toEqual(["scenario-a"]);
  });

  it("reports failed authentication with the configured method", () => {
    const snapshot = buildLocalAcpSnapshot({
      ...identity,
      settings: decodeSettings({ commandPath: "test-agent", authMethodId: "grok-login" }),
      checkedAt: "2026-08-13T10:00:00.000Z",
      inspection: { status: "ready" },
      probeError: new AcpOperationError({
        reason: "authentication_failed",
        message: "Login required.",
        authMethods: [
          { id: "api-key", name: "API key", description: null, type: "env_var" },
          { id: "grok-login", name: "Log in with Grok", description: null, type: "agent" },
        ],
      }),
    });

    expect(snapshot).toMatchObject({
      installed: true,
      version: null,
      status: "warning",
      setup: { canAuthenticate: true },
      auth: { status: "unauthenticated", type: "agent", label: "Log in with Grok" },
      message: 'Sign in in provider settings using "Log in with Grok".',
    });
  });

  it("names the environment variables an env_var method needs", () => {
    const snapshot = buildLocalAcpSnapshot({
      ...identity,
      settings,
      checkedAt: "2026-08-13T10:00:00.000Z",
      inspection: { status: "ready" },
      probeError: new AcpOperationError({
        reason: "authentication_failed",
        message: "Login required.",
        authMethods: [
          {
            id: "api-key",
            name: "API key",
            description: null,
            type: "env_var",
            envVarNames: ["DEMO_API_KEY"],
          },
        ],
      }),
    });
    expect(snapshot.message).toBe(
      "Set DEMO_API_KEY under this instance's environment variables in provider settings. Noli will detect it on the next provider refresh.",
    );
  });

  it("reports an unconfigured or missing executable", () => {
    expect(
      buildLocalAcpSnapshot({
        ...identity,
        settings: decodeSettings({}),
        checkedAt: "2026-08-13T10:00:00.000Z",
        inspection: { status: "unconfigured" },
      }),
    ).toMatchObject({
      installed: false,
      status: "warning",
      message: "Configure a local ACP executable before starting a thread.",
    });
    expect(
      buildLocalAcpSnapshot({
        ...identity,
        settings,
        checkedAt: "2026-08-13T10:00:00.000Z",
        inspection: { status: "missing_runner" },
      }),
    ).toMatchObject({
      installed: false,
      status: "error",
      message: "Local ACP executable is not available on this environment's PATH.",
    });
  });

  it("reports a disabled instance as disabled", () => {
    expect(
      buildLocalAcpSnapshot({
        ...identity,
        settings: decodeSettings({ commandPath: "test-agent", enabled: false }),
        checkedAt: "2026-08-13T10:00:00.000Z",
        inspection: { status: "ready" },
      }),
    ).toMatchObject({
      enabled: false,
      status: "disabled",
      message: "Local ACP is disabled in Noli settings.",
    });
  });
});

describe("applyLocalAcpLiveConfiguration", () => {
  it("overlays live configuration without dropping probe-owned session capabilities", () => {
    const provider = buildLocalAcpSnapshot({
      ...identity,
      settings,
      checkedAt: "2026-08-13T10:00:00.000Z",
      inspection: { status: "ready" },
      probe: {
        probe: {
          instanceId: identity.instanceId,
          ready: true,
          authMethods: [],
          models: [{ id: "probe-model", name: "Probe model", description: null }],
          currentModelId: "probe-model",
          configOptions: [],
          sessionManagement: {
            canList: true,
            canLoad: true,
            canResume: true,
            canLogout: true,
            canDelete: true,
            canConfigureProviders: true,
          },
        },
        slashCommands: [],
        skills: [],
      },
    });

    expect(
      applyLocalAcpLiveConfiguration(
        provider,
        {
          models: [{ id: "live-model", name: "Live model", description: null }],
          currentModelId: "live-model",
          configOptions: [],
          modelsFromModelSelect: false,
        },
        [],
      ),
    ).toMatchObject({
      auth: { status: "unknown", canLogout: true },
      nativeSessions: { canList: true, canLoad: true, canResume: true },
      models: [{ slug: "live-model", isDefault: true }],
    });

    expect(
      applyLocalAcpLiveConfiguration(
        provider,
        { models: [], currentModelId: null, configOptions: [], modelsFromModelSelect: false },
        [],
      ).models,
    ).toEqual(provider.models);

    const liveOptions = [
      {
        id: "effort",
        label: "Effort",
        type: "select" as const,
        options: [{ id: "high", label: "High" }],
        currentValue: "high",
      },
    ];
    expect(
      applyLocalAcpLiveConfiguration(
        provider,
        {
          models: [],
          currentModelId: null,
          configOptions: liveOptions,
          modelsFromModelSelect: false,
        },
        [],
      ).models,
    ).toMatchObject([
      {
        slug: "probe-model",
        isDefault: true,
        capabilities: { optionDescriptors: [{ id: "effort", currentValue: "high" }] },
      },
    ]);

    // Session configOptions describe the current model only.
    const sharedMode = {
      id: "mode",
      label: "Mode",
      type: "select" as const,
      options: [{ id: "ask", label: "Ask" }],
      currentValue: "ask",
    };
    const twoModelList = [
      { id: "glm", name: "GLM", description: null },
      { id: "opus", name: "Opus", description: null },
    ];
    const afterGlm = applyLocalAcpLiveConfiguration(
      provider,
      {
        models: twoModelList,
        currentModelId: "glm",
        configOptions: [...liveOptions, sharedMode],
        modelOptionIds: ["effort"],
      },
      [],
    );
    expect(afterGlm.models.find((model) => model.slug === "glm")).toMatchObject({
      capabilities: { optionDescriptors: [{ id: "effort" }, { id: "mode" }] },
    });
    expect(
      afterGlm.models.find((model) => model.slug === "opus")?.capabilities?.optionDescriptors ?? [],
    ).toEqual([sharedMode]);
    // A later session on another model keeps the options learned for this one.
    const afterOpus = applyLocalAcpLiveConfiguration(
      afterGlm,
      {
        models: twoModelList,
        currentModelId: "opus",
        configOptions: [{ ...liveOptions[0]!, id: "thinking" }, sharedMode],
        modelOptionIds: ["thinking"],
      },
      [],
    ).models;
    expect(afterOpus.find((model) => model.slug === "glm")).toMatchObject({
      capabilities: { optionDescriptors: [{ id: "mode" }, { id: "effort" }] },
    });
    expect(afterOpus.find((model) => model.slug === "opus")).toMatchObject({
      capabilities: { optionDescriptors: [{ id: "thinking" }, { id: "mode" }] },
    });

    // Other models take the levels they advertise in `_meta`.
    const effort = {
      id: "effort",
      name: "Effort",
      category: "thought_level",
      type: "select" as const,
      currentValue: "high",
      options: [{ value: "high", name: "High" }],
    };
    const advertised = applyLocalAcpLiveConfiguration(
      provider,
      normalizeLocalAcpLiveConfiguration([effort], undefined, {
        currentModelId: "opus",
        availableModels: [
          { modelId: "opus", name: "Opus" },
          {
            modelId: "haiku",
            name: "Haiku",
            _meta: { reasoningEfforts: [{ value: "low", label: "Low" }], reasoningEffort: "low" },
          },
          { modelId: "glm", name: "GLM", _meta: { supportsReasoningEffort: false } },
        ],
      }),
      [],
    ).models.map((model) => model.capabilities?.optionDescriptors ?? []);
    expect(advertised).toEqual([
      [{ ...liveOptions[0]!, role: "reasoning" }],
      [
        {
          ...liveOptions[0]!,
          role: "reasoning",
          options: [{ id: "low", label: "Low" }],
          currentValue: "low",
        },
      ],
      [],
    ]);
  });

  it("keeps a richer probed catalog when a live session reports one provisional model", () => {
    const provider = providerWithModels(
      [
        { id: "auto", name: "Auto", description: null },
        { id: "qmodel", name: "Qwen", description: null },
        { id: "kmodel", name: "Kimi", description: null },
      ],
      "auto",
    );

    const fallbackSelected = applyLocalAcpLiveConfiguration(
      provider,
      {
        models: [{ id: "smodel", name: "Default", description: null }],
        currentModelId: "smodel",
        configOptions: [],
        modelsFromModelSelect: false,
      },
      [],
    );
    expect(fallbackSelected.models.map((m) => m.slug)).toEqual(["auto", "qmodel", "kmodel"]);
    expect(fallbackSelected.models.find((m) => m.slug === "auto")?.isDefault).toBe(true);

    const liveSelected = applyLocalAcpLiveConfiguration(
      provider,
      {
        models: [{ id: "auto", name: "Auto", description: null }],
        currentModelId: "qmodel",
        configOptions: [],
        modelsFromModelSelect: false,
      },
      [],
    );
    expect(liveSelected.models.map((m) => m.slug)).toEqual(["auto", "qmodel", "kmodel"]);
    expect(liveSelected.models.find((m) => m.slug === "qmodel")?.isDefault).toBe(true);
    expect(liveSelected.models.find((m) => m.slug === "auto")?.isDefault).not.toBe(true);
  });
});

// Advertises the model ids listed in the file named by its first argument.
const fakeAgentSource = `
import { readFileSync } from "node:fs";
import { createInterface } from "node:readline";
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\\n");
createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method } = JSON.parse(line);
  if (id === undefined) return;
  if (method === "initialize") {
    send({
      id,
      result: { protocolVersion: 1, agentCapabilities: { loadSession: true }, authMethods: [], agentInfo: { name: "fake", version: "1.5.9" } },
    });
  } else if (method === "session/new") {
    const modelIds = JSON.parse(readFileSync(process.argv[2], "utf8"));
    send({
      id,
      result: {
        sessionId: "probe-session",
        models: {
          currentModelId: modelIds[0],
          availableModels: modelIds.map((modelId) => ({ modelId, name: modelId })),
        },
      },
    });
    send({
      method: "session/update",
      params: {
        sessionId: "probe-session",
        update: { sessionUpdate: "available_commands_update", availableCommands: [{ name: "replay", description: "Replay" }] },
      },
    });
  } else {
    send({ id, result: {} });
  }
});
`;

const driverLayer = TestProviderHost.layer({ runBackgroundWork: false }).pipe(
  Layer.provideMerge(IdAllocator.layer),
  Layer.provideMerge(McpProviderSessions.layer),
  Layer.provideMerge(
    Layer.succeed(
      ProviderEventLoggers.ProviderEventLoggers,
      ProviderEventLoggers.NoOpProviderEventLoggers,
    ),
  ),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);

it.layer(driverLayer, { excludeTestServices: true })("LocalAcpDriver", (it) => {
  it.effect("has no default instance and keys continuation by instance", () =>
    Effect.gen(function* () {
      expect(LocalAcpDriver.metadata.hasDefaultInstance).toBe(false);
      expect(LocalAcpDriver.driverKind).toBe("localAcp");
      const instance = yield* LocalAcpDriver.create({
        instanceId: identity.instanceId,
        displayName: identity.displayName,
        enabled: true,
        environment: [],
        config: decodeSettings({}),
      });
      expect(instance.continuationIdentity.continuationKey).toBe(identity.continuationKey);
      expect(yield* instance.snapshot.getSnapshot).toMatchObject({
        installed: false,
        message: "Checking local ACP agent readiness...",
      });
    }),
  );

  it.effect("advertises the agent's models and re-probes after its caches are invalidated", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const directory = yield* fileSystem.makeTempDirectoryScoped({ prefix: "local-acp-driver-" });
      const agentPath = path.join(directory, "agent.mjs");
      const modelsPath = path.join(directory, "models.json");
      yield* fileSystem.writeFileString(agentPath, fakeAgentSource);
      yield* fileSystem.writeFileString(modelsPath, JSON.stringify(["old-model", "other-model"]));

      const instance = yield* LocalAcpDriver.create({
        instanceId: identity.instanceId,
        displayName: identity.displayName,
        enabled: true,
        environment: [],
        config: decodeSettings({
          commandPath: process.execPath,
          commandArgs: [agentPath, modelsPath],
        }),
      });
      const snapshots = instance.snapshot.streamChanges;
      const waitForModels = (expected: ReadonlyArray<string>) =>
        snapshots.pipe(
          Stream.filter(
            (snapshot) => snapshot.models.map((model) => model.slug).join() === expected.join(),
          ),
          Stream.runHead,
        );

      const probed = yield* waitForModels(["old-model", "other-model"]).pipe(
        Effect.forkScoped({ startImmediately: true }),
      );
      yield* instance.snapshot.refresh;
      const first = yield* Fiber.join(probed);
      expect(Option.getOrThrow(first)).toMatchObject({
        installed: true,
        version: "1.5.9",
        status: "ready",
        nativeSessions: { canLoad: true },
        slashCommands: [{ name: "replay", description: "Replay" }],
        models: [{ slug: "old-model", isDefault: true }, { slug: "other-model" }],
      });

      yield* fileSystem.writeFileString(modelsPath, JSON.stringify(["old-model", "new-model"]));
      const refreshed = yield* waitForModels(["old-model", "new-model"]).pipe(
        Effect.forkScoped({ startImmediately: true }),
      );
      yield* instance.invalidateCaches ?? Effect.void;
      yield* instance.snapshot.refresh;
      expect(Option.isSome(yield* Fiber.join(refreshed))).toBe(true);
    }),
  );
});
