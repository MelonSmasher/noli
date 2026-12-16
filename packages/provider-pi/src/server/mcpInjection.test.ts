import { assert, describe, expect, it } from "@effect/vitest";
import { EnvironmentId, ProviderInstanceId, ThreadId } from "@noli/contracts";

import {
  NOLI_MCP_BEARER_ENV,
  NOLI_MCP_BROWSER_TOOLS_ENV,
  NOLI_MCP_URL_ENV,
  NOLI_PI_RUNTIME_MODE_ENV,
  NOLI_PI_MCP_EXTENSION_PATH_ENV,
} from "./mcpExtensionSource.ts";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as NodePath from "effect/Path";
import * as NodeFS from "effect/FileSystem";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  buildPiRpcLaunch,
  materializePiNoliMcpExtension,
  resolvePiLaunchArgs,
} from "./mcpInjection.ts";
import { PI_NOLI_MCP_EXTENSION_SOURCE } from "./mcpExtensionSource.ts";
const threadId = ThreadId.make("thread-pi-noli-mcp");

const mcpSession = {
  environmentId: EnvironmentId.make("environment-pi-noli-mcp"),
  threadId,
  providerSessionId: "mcp-session-pi",
  providerInstanceId: ProviderInstanceId.make("pi"),
  endpoint: "http://127.0.0.1:43123/mcp",
  authorizationHeader: "Bearer secret-pi-token",
  browserToolsAvailable: true,
};

describe("pi Noli MCP injection", () => {
  it("always adds the permission bridge and configures MCP when available", () => {
    const resolvedArgs = resolvePiLaunchArgs(
      "--extension=/home/user/.pi/agent/extensions/demo.ts --session-dir=/tmp/pi-sessions --provider=anthropic --model=claude-sonnet --tools='' --name=-review --extension-flag=kept",
    );
    assert.isTrue(resolvedArgs.ok);
    if (!resolvedArgs.ok) return;
    const launch = buildPiRpcLaunch({
      launchArgs: resolvedArgs.args,
      environment: { PATH: "/usr/bin" },
      mcpSession,
      extensionPath: "/tmp/cache/pi-noli-mcp-extension.ts",
      runtimeMode: "approval-required",
    });
    assert.deepEqual(launch.args, [
      "--mode",
      "rpc",
      "--extension",
      "/home/user/.pi/agent/extensions/demo.ts",
      "--session-dir",
      "/tmp/pi-sessions",
      "--provider",
      "anthropic",
      "--model",
      "claude-sonnet",
      "--tools",
      "",
      "--name",
      "-review",
      "--extension-flag=kept",
      "--extension",
      "/tmp/cache/pi-noli-mcp-extension.ts",
    ]);
    assert.notInclude(launch.args, "--no-extensions");
    assert.equal(launch.env[NOLI_MCP_URL_ENV], "http://127.0.0.1:43123/mcp");
    assert.equal(launch.env[NOLI_MCP_BEARER_ENV], "secret-pi-token");
    for (const preview of [false, true]) {
      const gated = buildPiRpcLaunch({
        launchArgs: [],
        environment: {},
        extensionPath: "/tmp/extension.ts",
        mcpSession: { ...mcpSession, capabilities: new Set(preview ? ["preview" as const] : []) },
      });
      assert.equal(gated.env[NOLI_MCP_BROWSER_TOOLS_ENV], preview ? "1" : "0");
    }
    assert.equal(launch.env[NOLI_PI_RUNTIME_MODE_ENV], "approval-required");
    assert.equal(launch.env[NOLI_PI_MCP_EXTENSION_PATH_ENV], "/tmp/cache/pi-noli-mcp-extension.ts");

    const permissionOnly = buildPiRpcLaunch({
      launchArgs: [],
      environment: {
        [NOLI_MCP_URL_ENV]: "http://127.0.0.1:9999/stale",
        [NOLI_MCP_BEARER_ENV]: "stale-token",
        [NOLI_MCP_BROWSER_TOOLS_ENV]: "1",
        [NOLI_PI_MCP_EXTENSION_PATH_ENV]: "/stale/extension.ts",
      },
      mcpSession: undefined,
      extensionPath: "/tmp/cache/pi-noli-mcp-extension.ts",
      runtimeMode: "auto-accept-edits",
    });
    assert.deepEqual(permissionOnly.args, [
      "--mode",
      "rpc",
      "--extension",
      "/tmp/cache/pi-noli-mcp-extension.ts",
    ]);
    assert.isUndefined(permissionOnly.env[NOLI_MCP_URL_ENV]);
    assert.isUndefined(permissionOnly.env[NOLI_MCP_BEARER_ENV]);
    assert.isUndefined(permissionOnly.env[NOLI_MCP_BROWSER_TOOLS_ENV]);
    assert.equal(permissionOnly.env[NOLI_PI_RUNTIME_MODE_ENV], "auto-accept-edits");
    assert.equal(
      permissionOnly.env[NOLI_PI_MCP_EXTENSION_PATH_ENV],
      "/tmp/cache/pi-noli-mcp-extension.ts",
    );
  });

  it("forces tools and user extensions off for unattended text generation", () => {
    const launch = buildPiRpcLaunch({
      launchArgs: [
        "--tools",
        "read,write",
        "--extension",
        "/home/user/.pi/agent/extensions/demo.ts",
        "--extension=./second.ts",
        "--provider",
        "anthropic",
      ],
      environment: {},
      mcpSession,
      extensionPath: "/tmp/cache/pi-noli-mcp-extension.ts",
      sessionPath: "/fake/persisted.jsonl",
      ephemeral: true,
      shortLived: true,
      disableExtensions: true,
      disableTools: true,
    });
    assert.deepEqual(launch.args, [
      "--mode",
      "rpc",
      "--no-session",
      "--provider",
      "anthropic",
      "--offline",
      "--no-extensions",
      "--no-tools",
    ]);
    const alreadyOffline = buildPiRpcLaunch({
      launchArgs: ["--offline"],
      environment: {},
      mcpSession: undefined,
      extensionPath: undefined,
      ephemeral: true,
      shortLived: true,
    });
    assert.deepEqual(alreadyOffline.args, ["--mode", "rpc", "--no-session", "--offline"]);
    assert.deepInclude(resolvePiLaunchArgs("--mode text"), {
      ok: false,
      message: "Pi launch argument '--mode' is controlled by Noli and cannot be overridden.",
    });
    assert.deepInclude(resolvePiLaunchArgs("--session old.jsonl"), { ok: false });
    assert.deepInclude(resolvePiLaunchArgs("prompt pi immediately"), { ok: false });
    assert.deepInclude(resolvePiLaunchArgs("--plan @instructions.md"), { ok: false });
  });
});

describe("materializePiNoliMcpExtension", () => {
  // A pi launch concurrent with the materialize reads the extension file from
  // disk; a truncate-then-write exposes an empty or partial file mid-write and
  // the launch loads a broken extension.
  it.live("never exposes a torn extension file to a concurrent reader", () =>
    Effect.gen(function* () {
      const fs = yield* NodeFS.FileSystem;
      const path = yield* NodePath.Path;
      const directory = yield* fs.makeTempDirectoryScoped({ prefix: "noli-pi-atomic-" });
      const anomalies: Array<string> = [];
      const stopAfter = 120;
      const writer = yield* Effect.forkChild(
        Effect.gen(function* () {
          for (let index = 0; index < stopAfter; index += 1) {
            yield* fs
              .remove(path.join(directory, "pi-noli-mcp-extension.ts"), { force: true })
              .pipe(Effect.ignore);
            yield* Effect.all(
              [materializePiNoliMcpExtension(directory), materializePiNoliMcpExtension(directory)],
              { concurrency: "unbounded" },
            );
          }
        }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
      );
      const reader = yield* Effect.forkChild(
        Effect.forever(
          Effect.gen(function* () {
            const text = yield* fs
              .readFileString(path.join(directory, "pi-noli-mcp-extension.ts"))
              .pipe(Effect.option);
            if (Option.isNone(text)) return; // Missing between writes: legitimate.
            // A read that SUCCEEDS must return the full extension: an empty or
            // partial read means the writer truncated the file mid-write.
            if (text.value.length === 0) {
              anomalies.push("empty: truncated mid-write");
            } else if (text.value.length !== PI_NOLI_MCP_EXTENSION_SOURCE.length) {
              anomalies.push(
                `partial: ${text.value.length} of ${PI_NOLI_MCP_EXTENSION_SOURCE.length} chars`,
              );
            }
          }),
        ),
      );
      yield* Fiber.join(writer);
      yield* Fiber.interrupt(reader);
      expect(anomalies).toEqual([]);
    }).pipe(Effect.provide(NodeServices.layer)),
  );
});
