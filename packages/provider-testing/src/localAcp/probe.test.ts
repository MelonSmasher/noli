import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { describe, expect, it } from "@effect/vitest";
import { ProviderInstanceId } from "@noli/contracts";
import * as HostProcess from "@noli/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import { AcpRequestError, AcpTransportError } from "effect-acp/errors";

import { LocalAcpSettings } from "@noli/provider-core/localAcp/settings";
import { inspectLocalAcp, resolveLocalAcpSpawn } from "./server/launch.ts";
import {
  localAcpProbeFailure,
  normalizeLocalAcpAuthMethods,
  normalizeLocalAcpCommands,
  normalizeLocalAcpLiveConfiguration,
  probeLocalAcpConfiguration,
} from "./server/probe.ts";

const decodeSettings = Schema.decodeSync(LocalAcpSettings);

describe("local ACP launch", () => {
  const hostEnvironment = { PATH: "/missing-host-bin", INHERITED: "host" };

  it.effect("resolves a local command on the selected environment", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const directory = yield* fileSystem.makeTempDirectoryScoped({ prefix: "noli-acp-local-" });
      const commandPath = path.join(directory, "local-agent");
      yield* fileSystem.writeFileString(commandPath, "#!/bin/sh\n");
      yield* fileSystem.chmod(commandPath, 0o755);
      const environment = { ...hostEnvironment, PATH: directory };
      const settings = decodeSettings({
        commandPath: "local-agent",
        commandArgs: ["--acp", "", " spaced ", "$(touch injected); $VALUE"],
      });

      // Without an instance environment the host's PATH is searched.
      expect(yield* inspectLocalAcp(settings)).toEqual({ status: "missing_runner" });
      expect(yield* inspectLocalAcp(settings, environment)).toEqual({ status: "ready" });
      expect(yield* resolveLocalAcpSpawn(settings, "/workspace", environment)).toEqual({
        command: commandPath,
        args: ["--acp", "", " spaced ", "$(touch injected); $VALUE"],
        cwd: "/workspace",
        env: environment,
        shell: false,
      });
    }).pipe(
      Effect.scoped,
      Effect.provideService(HostProcess.Environment, hostEnvironment),
      Effect.provide(NodeServices.layer),
    ),
  );

  it.effect("reports unconfigured, missing or non-executable commands", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const directory = yield* fileSystem.makeTempDirectoryScoped({
        prefix: "noli-acp-local-missing-",
      });
      const environment = { PATH: directory };
      const unconfigured = decodeSettings({});
      expect(yield* inspectLocalAcp(unconfigured, environment)).toEqual({
        status: "unconfigured",
      });
      expect(
        yield* resolveLocalAcpSpawn(unconfigured, "/workspace", environment).pipe(Effect.flip),
      ).toMatchObject({ reason: "agent_not_configured" });

      const nonExecutable = `${directory}/non-executable`;
      yield* fileSystem.writeFileString(nonExecutable, "#!/bin/sh\n");
      yield* fileSystem.chmod(nonExecutable, 0o644);
      for (const commandPath of ["local-agent", `${directory}/missing`, directory, nonExecutable]) {
        const settings = decodeSettings({ commandPath });
        expect(yield* inspectLocalAcp(settings, environment)).toEqual({
          status: "missing_runner",
        });
        expect(
          yield* resolveLocalAcpSpawn(settings, "/workspace", environment).pipe(Effect.flip),
        ).toMatchObject({
          reason: "runner_unavailable",
          message: "Local ACP executable is not available on this environment's PATH.",
        });
      }
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});

describe("local ACP probe normalization", () => {
  it("reads the catalog from session model state when there is no model select", () => {
    expect(
      normalizeLocalAcpLiveConfiguration([], undefined, {
        currentModelId: "scenario-b",
        availableModels: [
          { modelId: "scenario-a", name: "Scenario A" },
          { modelId: "scenario-b", name: "Scenario B", description: "Second" },
          { modelId: "scenario-a", name: "Duplicate" },
        ],
      }),
    ).toEqual({
      models: [
        { id: "scenario-a", name: "Scenario A", description: null },
        { id: "scenario-b", name: "Scenario B", description: "Second" },
      ],
      currentModelId: "scenario-b",
      configOptions: [],
      modelOptionIds: [],
      modelsFromModelSelect: false,
    });
  });

  it("splits skills from slash commands", () => {
    expect(
      normalizeLocalAcpCommands([
        { name: "plan", description: "Plan", input: { type: "text", hint: "topic" } },
        { name: "PLAN", description: "Duplicate" },
        { name: "$review", description: "Review skill" },
      ]),
    ).toEqual({
      slashCommands: [{ name: "plan", description: "Plan", input: { hint: "topic" } }],
      skills: [
        {
          name: "review",
          description: "Review skill",
          path: "acp://skill/review",
          scope: "agent",
          enabled: true,
        },
      ],
    });
  });

  it("keeps env_var variable names and drops unbounded ids", () => {
    expect(
      normalizeLocalAcpAuthMethods([
        {
          id: "api-key",
          name: "API key",
          type: "env_var",
          vars: [{ name: "DEMO_API_KEY" }],
          link: "https://example.com/keys",
        },
        { id: " padded ", name: "Padded" },
        { id: "login", name: "" },
      ]),
    ).toEqual([
      {
        id: "api-key",
        name: "API key",
        description: null,
        type: "env_var",
        envVarNames: ["DEMO_API_KEY"],
        link: "https://example.com/keys",
      },
      { id: "login", name: "login", description: null, type: "agent" },
    ]);
  });

  it("classifies authentication failures", () => {
    expect(
      localAcpProbeFailure(
        new AcpRequestError({
          method: "session/new",
          code: -32000,
          errorMessage: "Authentication required",
        }),
      ).reason,
    ).toBe("authentication_failed");
    expect(
      localAcpProbeFailure(
        new AcpTransportError({ detail: "Agent exited with code 1", cause: new Error("exit") }),
      ).reason,
    ).toBe("probe_failed");
  });
});

const probeAgentSource = `
import { createInterface } from "node:readline";
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\\n");
createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method } = JSON.parse(line);
  if (id === undefined) return;
  if (method === "initialize") {
    send({ id, result: { protocolVersion: 1, agentCapabilities: {}, authMethods: [], agentInfo: { name: "probe", version: "2.0.0" } } });
  } else if (method === "session/new") {
    send({
      id,
      result: {
        sessionId: "probe-session",
        models: {
          currentModelId: "first",
          availableModels: [{ modelId: "first", name: "First" }, { modelId: "second", name: "Second" }],
        },
      },
    });
    send({
      method: "session/update",
      params: { sessionId: "probe-session", update: { sessionUpdate: "available_commands_update", availableCommands: [] } },
    });
  } else {
    send({ id, result: {} });
  }
});
`;

describe("probeLocalAcpConfiguration", () => {
  it.effect("reads models, version and commands from a disposable session", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const directory = yield* fileSystem.makeTempDirectoryScoped({ prefix: "noli-acp-probe-" });
      const agentPath = path.join(directory, "agent.mjs");
      yield* fileSystem.writeFileString(agentPath, probeAgentSource);
      const result = yield* probeLocalAcpConfiguration({
        instanceId: ProviderInstanceId.make("localAcp_probe"),
        settings: decodeSettings({ commandPath: process.execPath, commandArgs: [agentPath] }),
        cwd: directory,
        environment: process.env,
      });
      expect(result.probe).toMatchObject({
        agentVersion: "2.0.0",
        models: [
          { id: "first", name: "First" },
          { id: "second", name: "Second" },
        ],
        currentModelId: "first",
      });
      expect(result.slashCommands).toEqual([]);
    }).pipe(Effect.scoped, Effect.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer))),
  );
});
