// oxlint-disable effecttsgo/node-builtin-import -- the fake CLI and its leftover child are real processes.
import type * as ClaudeSdk from "@anthropic-ai/claude-agent-sdk";
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { ProviderSessionId, ThreadId } from "@noli/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Deferred from "effect/Deferred";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";

import * as HostProcess from "@noli/shared/HostProcess";
import { AgentScope } from "@noli/shared/AgentScope";
import { ProviderEventLoggers } from "@noli/provider-core/server/ProviderEventLoggers";
import { makeProviderFailure } from "@noli/provider-core/server/failure";
import { signalProcessGroup } from "@noli/provider-core/server/processGroup";
import * as ServerConfig from "../../config.ts";
import * as PortScanner from "../../preview/PortScanner.ts";
import * as NativeTelemetry from "../../resourceTelemetry/NativeTelemetryClient.ts";
import * as ResourceMonitorBinary from "../../resourceTelemetry/ResourceMonitorBinary.ts";
import {
  CLAUDE_SHELL_WRAPPER,
  ClaudeAgentSdkQueryRunner,
  type ClaudeAgentSdkBindings,
  type ClaudeAgentSdkQueryOpenInput,
  claudeFdMarkedProcesses,
  claudeRealShell,
  claudeSameProcesses,
  claudeShellEnvironment,
  layerQueryRunner,
  makeClaudeDescendantPoll,
  makeLayerQueryRunner,
  spareMacOsAppBundles,
  spawnClaudeProcessGroup,
} from "./ClaudeAdapter.ts";

const FORK_SESSION_ID = "11111111-1111-4111-8111-111111111111";

const sessionEntry = (uuid: string, parentUuid: string | null, message: unknown) => ({
  type: parentUuid === null ? "user" : "assistant",
  uuid,
  parentUuid,
  sessionId: FORK_SESSION_ID,
  cwd: "/repo",
  isSidechain: false,
  timestamp: "2026-10-01T00:00:00.000Z",
  message,
});

const writeClaudeSession = Effect.fnUntraced(function* (
  configDir: string,
  entries: ReadonlyArray<unknown> = [
    sessionEntry("aaaaaaaa-0000-4000-8000-000000000001", null, { role: "user", content: "hello" }),
    sessionEntry("aaaaaaaa-0000-4000-8000-000000000002", "aaaaaaaa-0000-4000-8000-000000000001", {
      role: "assistant",
      content: [{ type: "text", text: "hi" }],
    }),
  ],
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const projectDir = path.join(configDir, "projects", "-repo");
  yield* fileSystem.makeDirectory(projectDir, { recursive: true });
  yield* fileSystem.writeFileString(
    path.join(projectDir, `${FORK_SESSION_ID}.jsonl`),
    entries.map((line) => JSON.stringify(line)).join("\n"),
  );
  return projectDir;
});

const makeTestQueryRunner = (sdk: ClaudeAgentSdkBindings = {}) =>
  makeLayerQueryRunner(sdk).pipe(
    Layer.provide(PortScanner.layerTest),
    Layer.provide(Layer.succeed(ProviderEventLoggers, { native: undefined, canonical: undefined })),
    Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
  );

it.effect("forks a session stored under the instance's own CLAUDE_CONFIG_DIR", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const configDir = yield* fileSystem.makeTempDirectoryScoped({
        prefix: "noli-claude-fork-config-",
      });
      const projectDir = yield* writeClaudeSession(configDir);
      const hostConfigDir = (yield* HostProcess.Environment).CLAUDE_CONFIG_DIR;
      let inProcessForkCalls = 0;

      const runner = yield* ClaudeAgentSdkQueryRunner.pipe(
        Effect.provide(
          makeLayerQueryRunner({
            forkSession: (...args) => {
              inProcessForkCalls += 1;
              return Promise.reject(
                new Error(`Unexpected in-process forkSession call: ${JSON.stringify(args)}`),
              );
            },
          }).pipe(
            Layer.provide(PortScanner.layerTest),
            Layer.provide(
              Layer.succeed(ProviderEventLoggers, { native: undefined, canonical: undefined }),
            ),
          ),
        ),
      );
      const forked = yield* runner.forkSession({
        sessionId: FORK_SESSION_ID,
        options: { dir: "/repo" },
        environment: { ...process.env, CLAUDE_CONFIG_DIR: configDir },
        threadId: ThreadId.make("thread-fork-config-dir"),
        providerSessionId: ProviderSessionId.make("session-fork-config-dir"),
      });

      assert.notEqual(forked.sessionId, FORK_SESSION_ID);
      const transcript = yield* fileSystem.readFileString(
        path.join(projectDir, `${forked.sessionId}.jsonl`),
      );
      assert.include(transcript, '"content":"hello"');
      assert.include(transcript, '"text":"hi"');
      const inheritedHead = transcript
        .trim()
        .split("\n")
        .findLast((line) => line.includes('"type":"assistant"'))
        ?.match(/"uuid"\s*:\s*"([^"]+)"/)?.[1];
      assert.isString(inheritedHead);
      assert.equal(forked.headMessageId, inheritedHead);
      assert.equal((yield* HostProcess.Environment).CLAUDE_CONFIG_DIR, hostConfigDir);
      assert.equal(inProcessForkCalls, 0);
    }),
  ).pipe(Effect.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer))),
);

it.effect("finds a subagent's launch call under the instance's own CLAUDE_CONFIG_DIR", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const configDir = yield* fileSystem.makeTempDirectoryScoped({
        prefix: "noli-claude-subagent-config-",
      });
      const subagentsDir = path.join(
        yield* writeClaudeSession(configDir),
        FORK_SESSION_ID,
        "subagents",
      );
      yield* fileSystem.makeDirectory(subagentsDir, { recursive: true });
      yield* fileSystem.writeFileString(
        path.join(subagentsDir, "agent-a1.jsonl"),
        JSON.stringify({
          ...sessionEntry("bbbbbbbb-0000-4000-8000-000000000001", null, {
            role: "user",
            content: "launch brief",
          }),
          isSidechain: true,
          agentId: "a1",
        }),
      );
      // Current CLIs record the launch call only in this sidecar, not in the transcript.
      yield* fileSystem.writeFileString(
        path.join(subagentsDir, "agent-a1.meta.json"),
        JSON.stringify({ agentType: "general-purpose", toolUseId: "toolu_launch" }),
      );

      const runner = yield* ClaudeAgentSdkQueryRunner.pipe(Effect.provide(makeTestQueryRunner()));
      const toolUseId = yield* runner.subagentLaunchToolUseId({
        sessionId: FORK_SESSION_ID,
        agentId: "a1",
        dir: "/repo",
        environment: { ...process.env, CLAUDE_CONFIG_DIR: configDir },
        threadId: ThreadId.make("thread-subagent-config-dir"),
        providerSessionId: ProviderSessionId.make("session-subagent-config-dir"),
      });

      assert.equal(toolUseId, "toolu_launch");
    }),
  ).pipe(Effect.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer))),
);

const realQueryRunner = makeTestQueryRunner();

const resumedMcpQueryInput = {
  threadId: ThreadId.make("thread-restart-registration"),
  providerSessionId: ProviderSessionId.make("session-restart-registration"),
  options: {
    resume: FORK_SESSION_ID,
    model: "claude-sonnet-4-6",
    tools: [],
    permissionMode: "default",
    mcpServers: {
      "noli-code": {
        type: "http",
        url: "http://localhost:3773/mcp",
        headers: { Authorization: "Bearer test-mcp-credential" },
      },
    },
  },
} satisfies ClaudeAgentSdkQueryOpenInput;

it.effect("resumes a session whose history exceeds the status-probe output limit", () =>
  Effect.gen(function* () {
    const fileSystem = yield* FileSystem.FileSystem;
    const configDir = yield* fileSystem.makeTempDirectoryScoped({
      prefix: "noli-claude-large-history-",
    });
    yield* writeClaudeSession(configDir, [
      sessionEntry("aaaaaaaa-0000-4000-8000-000000000001", null, {
        role: "user",
        content: "x".repeat(9 * 1024 * 1024),
      }),
    ]);
    const queryCalls: Array<Parameters<typeof ClaudeSdk.query>[0]> = [];
    const runner = yield* ClaudeAgentSdkQueryRunner.pipe(
      Effect.provide(
        makeTestQueryRunner({
          query: (input) => {
            queryCalls.push(input);
            return { close: () => {} } as unknown as ClaudeSdk.Query;
          },
        }),
      ),
    );
    const { mcpServers: _mcpServers, ...options } = resumedMcpQueryInput.options;
    const session = yield* runner.open({
      ...resumedMcpQueryInput,
      resume: true,
      options: { ...options, cwd: "/repo", env: { ...process.env, CLAUDE_CONFIG_DIR: configDir } },
    });
    yield* Effect.addFinalizer(() => session.close.pipe(Effect.orDie));
    assert.equal(queryCalls.length, 1);
    assert.equal(queryCalls[0]?.options?.resume, FORK_SESSION_ID);
  }).pipe(Effect.provide(NodeServices.layer)),
);

it.effect(
  "reopens a stalled MCP registration with every server before delivering the resumed prompt",
  () =>
    Effect.gen(function* () {
      const input = {
        ...resumedMcpQueryInput,
        options: {
          ...resumedMcpQueryInput.options,
          mcpServers: {
            tracker: { type: "http", url: "http://localhost:3900/mcp/" },
            offline: { type: "http", url: "http://10.255.255.1:3900/mcp/" },
            ...resumedMcpQueryInput.options.mcpServers,
          },
        },
      } satisfies ClaudeAgentSdkQueryOpenInput;
      const registrationStarted = Promise.withResolvers<void>();
      const disposalStarted = Promise.withResolvers<void>();
      const finishDisposal = Promise.withResolvers<void>();
      const prompts: AsyncIterable<ClaudeSdk.SDKUserMessage>[] = [];
      const queryCalls: Array<Parameters<typeof ClaudeSdk.query>[0]> = [];
      let firstCloseCalls = 0;
      let secondCloseCalls = 0;
      const secondRegistrationCalls: Array<Record<string, ClaudeSdk.McpServerConfig>> = [];
      const firstRegistration = () => {
        registrationStarted.resolve();
        return new Promise<ClaudeSdk.McpSetServersResult>(() => {});
      };
      const secondRegistration = async (servers: Record<string, ClaudeSdk.McpServerConfig>) => {
        secondRegistrationCalls.push(servers);
        return {
          added: ["tracker", "offline", "noli-code"],
          removed: [],
          errors: { offline: "connection timed out" },
        };
      };
      const runner = yield* ClaudeAgentSdkQueryRunner.pipe(
        Effect.provide(
          makeTestQueryRunner({
            query: (input) => {
              queryCalls.push(input);
              const { prompt } = input;
              assert.notTypeOf(prompt, "string");
              if (typeof prompt === "string") throw new Error("Expected streaming input");
              prompts.push(prompt);
              return {
                initializationResult: async () => ({}),
                setMcpServers: prompts.length === 1 ? firstRegistration : secondRegistration,
                close: () => {
                  if (prompts.length === 1) firstCloseCalls += 1;
                  else secondCloseCalls += 1;
                },
                [Symbol.asyncDispose]: async () => {
                  firstCloseCalls += 1;
                  disposalStarted.resolve();
                  await finishDisposal.promise;
                },
              } as unknown as ClaudeSdk.Query;
            },
          }),
        ),
      );
      const opening = yield* runner.open(input).pipe(Effect.forkChild);
      yield* Effect.promise(() => registrationStarted.promise);
      yield* TestClock.adjust("90 seconds");
      yield* Effect.promise(() => disposalStarted.promise);
      assert.equal(queryCalls.length, 1);
      finishDisposal.resolve();
      const session = yield* Fiber.join(opening);
      yield* Effect.addFinalizer(() => session.close.pipe(Effect.orDie));

      assert.equal(firstCloseCalls, 1);
      assert.equal(secondCloseCalls, 0);
      assert.equal(queryCalls.length, 2);
      for (const call of queryCalls) {
        assert.equal(call.options?.resume, FORK_SESSION_ID);
        assert.isUndefined(call.options?.mcpServers);
      }
      assert.deepEqual(secondRegistrationCalls, [input.options.mcpServers]);
      assert.isUndefined(session.unavailableMcpServers);
      const message = {
        type: "user",
        message: { role: "user", content: "Continue where you left off." },
        parent_tool_use_id: null,
        session_id: FORK_SESSION_ID,
      } satisfies ClaudeSdk.SDKUserMessage;
      yield* session.offer(message);
      assert.isTrue((yield* Effect.promise(() => prompts[0]![Symbol.asyncIterator]().next())).done);
      const delivered = yield* Effect.promise(() => prompts[1]![Symbol.asyncIterator]().next());
      assert.deepEqual(delivered.value, message);
      assert.isFalse(delivered.done);
    }),
);

it.effect("drops the user's MCP servers when registration stalls on the retry too", () =>
  Effect.gen(function* () {
    const input = {
      ...resumedMcpQueryInput,
      options: {
        ...resumedMcpQueryInput.options,
        mcpServers: {
          offline: { type: "http", url: "http://10.255.255.1:3900/mcp/" },
          ...resumedMcpQueryInput.options.mcpServers,
        },
      },
    } satisfies ClaudeAgentSdkQueryOpenInput;
    const stalled = [Promise.withResolvers<void>(), Promise.withResolvers<void>()];
    const registrations: Array<Record<string, ClaudeSdk.McpServerConfig>> = [];
    const runner = yield* ClaudeAgentSdkQueryRunner.pipe(
      Effect.provide(
        makeTestQueryRunner({
          query: () => {
            const attempt = registrations.length;
            return {
              initializationResult: async () => ({}),
              setMcpServers: (servers: Record<string, ClaudeSdk.McpServerConfig>) => {
                registrations.push(servers);
                if (attempt === 2) {
                  return Promise.resolve({ added: ["noli-code"], removed: [], errors: {} });
                }
                stalled[attempt]!.resolve();
                return new Promise<ClaudeSdk.McpSetServersResult>(() => {});
              },
              close: () => {},
              [Symbol.asyncDispose]: async () => {},
            } as unknown as ClaudeSdk.Query;
          },
        }),
      ),
    );
    const opening = yield* runner.open(input).pipe(Effect.forkChild);
    for (const attempt of stalled) {
      yield* Effect.promise(() => attempt.promise);
      yield* TestClock.adjust("90 seconds");
    }
    const session = yield* Fiber.join(opening);
    yield* Effect.addFinalizer(() => session.close.pipe(Effect.orDie));

    assert.deepEqual(registrations, [
      input.options.mcpServers,
      input.options.mcpServers,
      resumedMcpQueryInput.options.mcpServers,
    ]);
    assert.deepEqual(session.unavailableMcpServers, ["offline"]);
  }),
);

it.effect.each([
  { case: "a readable rule list", errors: undefined, readable: true },
  { case: "a settings file Claude skipped", errors: [{ file: "settings.json" }], readable: false },
])("reads Claude's permission rules only when no settings file was skipped: $case", (testCase) =>
  Effect.gen(function* () {
    const rules = [{ behavior: "deny" as const, rule: "mcp__probe__redeploy" }];
    const runner = yield* ClaudeAgentSdkQueryRunner.pipe(
      Effect.provide(
        makeTestQueryRunner({
          query: () =>
            ({
              close: () => {},
              request: async () => ({
                response:
                  "response" in testCase
                    ? testCase.response
                    : { state: { rules, errors: testCase.errors } },
              }),
            }) as unknown as ClaudeSdk.Query,
        }),
      ),
    );
    const { mcpServers: _mcpServers, ...options } = resumedMcpQueryInput.options;
    const session = yield* runner.open({ ...resumedMcpQueryInput, options });
    yield* Effect.addFinalizer(() => session.close.pipe(Effect.orDie));
    const exit = yield* Effect.exit(session.listPermissionRules);
    if (testCase.readable) assert.deepEqual(exit, Exit.succeed(rules));
    else assert.isTrue(Exit.isFailure(exit));
  }),
);

it.effect("times out a CLI that never boots", () =>
  Effect.gen(function* () {
    const bootWait = "5 minutes" as const;
    const attempts = [Promise.withResolvers<void>(), Promise.withResolvers<void>()];
    const booted = Promise.withResolvers<void>();
    let queryCallCount = 0;
    const runner = yield* ClaudeAgentSdkQueryRunner.pipe(
      Effect.provide(
        makeTestQueryRunner({
          query: () => {
            queryCallCount += 1;
            const waiting = attempts[queryCallCount - 1]!;
            return {
              initializationResult: () => {
                waiting.resolve();
                return booted.promise;
              },
              // The CLI answers control requests only after it has booted.
              setMcpServers: async () => {
                waiting.resolve();
                await booted.promise;
                return { added: ["noli-code"], removed: [], errors: {} };
              },
              close: () => {},
              [Symbol.asyncDispose]: async () => {},
            } as unknown as ClaudeSdk.Query;
          },
        }),
      ),
    );
    const { resume, ...options } = resumedMcpQueryInput.options;
    const opening = yield* runner
      .open({ ...resumedMcpQueryInput, options: { ...options, sessionId: resume } })
      .pipe(Effect.result, Effect.forkChild);
    yield* Effect.promise(() => attempts[0]!.promise);
    yield* TestClock.adjust(bootWait);
    yield* Effect.promise(() => attempts[1]!.promise);
    yield* TestClock.adjust(bootWait);
    const result = yield* Fiber.join(opening);

    assert.equal(result._tag, "Failure");
    assert.equal(queryCallCount, 2);
    if (result._tag === "Failure")
      assert.equal(
        makeProviderFailure({
          cause: { _tag: "ProviderAdapterTurnStartError", cause: result.failure },
        }).message,
        "Claude timed out while starting up. Retry the turn; if it keeps failing, check Claude and the server logs.",
      );
  }),
);

function fakeClaudeCli(script: string): string {
  const dir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-claude-cli-"));
  const cli = NodePath.join(dir, "claude");
  NodeFS.writeFileSync(cli, `#!/bin/sh\n${script}\n`, { mode: 0o755 });
  return cli;
}

const openFakeCli = (cli: string, env?: Record<string, string | undefined>) =>
  Effect.gen(function* () {
    const runner = yield* ClaudeAgentSdkQueryRunner;
    return yield* runner.open({
      threadId: ThreadId.make("thread-fake-cli"),
      providerSessionId: ProviderSessionId.make("session-fake-cli"),
      options: {
        sessionId: "native-session-fake-cli",
        model: "claude-sonnet-4-6",
        tools: [],
        permissionMode: "default",
        pathToClaudeCodeExecutable: cli,
        ...(env === undefined ? {} : { env }),
      },
    });
  });

const isMacOs = HostProcess.Platform.defaultValue() === "darwin";
const resourceMonitorBuilt = NodeFS.existsSync(
  NodePath.resolve(
    import.meta.dirname,
    "../../../../../native/resource-monitor/target/release/noli-resource-monitor",
  ),
);
// On macOS a detached job is found by the marker its shell holds, which the resource monitor reads.
const fdMarkerQueryRunner = layerQueryRunner.pipe(
  Layer.provide(PortScanner.layerTest),
  Layer.provide(Layer.succeed(ProviderEventLoggers, { native: undefined, canonical: undefined })),
  Layer.provideMerge(NativeTelemetry.layer.pipe(Layer.provide(ResourceMonitorBinary.layer))),
  Layer.provideMerge(ServerConfig.layerTest(process.cwd(), { prefix: "noli-claude-fd-marker-" })),
  Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);
const monitorHealthy = Effect.gen(function* () {
  const { latest, changes } = yield* (yield* NativeTelemetry.NativeTelemetryClient).subscribeHealth;
  // A degraded monitor still answers commands.
  const answers = (status: string) => status === "healthy" || status === "degraded";
  if (answers(latest.status)) return;
  yield* changes.pipe(
    Stream.filter((health) => answers(health.status)),
    Stream.take(1),
    Stream.runDrain,
  );
});

describe.skipIf(HostProcess.Platform.defaultValue() === "win32")("Claude CLI process", () => {
  // The leftover child holds a FIFO open; its death produces EOF without polling.
  it.effect("stops what the CLI left running when the session closes", () =>
    Effect.gen(function* () {
      const cli = fakeClaudeCli(
        [
          'dir=$(dirname "$0")',
          'sleep 600 > "$dir/alive" &',
          'echo $! > "$dir/leftover.pid"',
          "cat > /dev/null",
        ].join("\n"),
      );
      const dir = NodePath.dirname(cli);
      NodeChildProcess.execFileSync("mkfifo", [NodePath.join(dir, "alive")]);
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          try {
            process.kill(Number(NodeFS.readFileSync(NodePath.join(dir, "leftover.pid"), "utf8")));
          } catch {}
          NodeFS.rmSync(dir, { recursive: true, force: true });
        }),
      );
      const alive = NodeFS.createReadStream(NodePath.join(dir, "alive"));
      const leftoverStarted = new Promise<void>((resolve) => alive.once("open", () => resolve()));
      const leftoverStopped = new Promise<void>((resolve) => alive.once("close", () => resolve()));
      alive.resume();

      const stopped = yield* Deferred.make<string>();
      const session = yield* openFakeCli(cli).pipe(
        Effect.provide(
          realQueryRunner.pipe(
            Layer.provide(
              Layer.succeed(AgentScope, {
                ...AgentScope.defaultValue(),
                wrap: ({ command, args }) =>
                  Effect.succeed({ command, args, unit: "noli-claude-test.scope" }),
                stop: (unit) => Deferred.succeed(stopped, unit).pipe(Effect.asVoid),
              }),
            ),
          ),
        ),
      );
      yield* Effect.promise(() => leftoverStarted);
      yield* session.close;
      yield* Effect.promise(() => leftoverStopped);
      assert.strictEqual(yield* Deferred.await(stopped), "noli-claude-test.scope");
    }),
  );

  // The default AgentScope is what macOS gets: no systemd scope to catch a job outside the CLI's group.
  it.effect("stops a job the CLI started in its own process group when the session closes", () =>
    Effect.gen(function* () {
      const cli = fakeClaudeCli(
        [
          'dir=$(dirname "$0")',
          `perl -e 'setpgrp(0, 0); exec @ARGV' sleep 600 > "$dir/alive" &`,
          'echo $! > "$dir/leftover.pid"',
          "cat > /dev/null",
        ].join("\n"),
      );
      const dir = NodePath.dirname(cli);
      NodeChildProcess.execFileSync("mkfifo", [NodePath.join(dir, "alive")]);
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          try {
            process.kill(Number(NodeFS.readFileSync(NodePath.join(dir, "leftover.pid"), "utf8")));
          } catch {}
          NodeFS.rmSync(dir, { recursive: true, force: true });
        }),
      );
      const alive = NodeFS.createReadStream(NodePath.join(dir, "alive"));
      const leftoverStarted = new Promise<void>((resolve) => alive.once("open", () => resolve()));
      const leftoverStopped = new Promise<void>((resolve) => alive.once("close", () => resolve()));
      alive.resume();

      const session = yield* openFakeCli(cli).pipe(Effect.provide(realQueryRunner));
      yield* Effect.promise(() => leftoverStarted);
      yield* session.close;
      yield* Effect.promise(() => leftoverStopped);
    }),
  );

  // A Bash call's shell leads its own group and exits at once, so its `nohup … &` job is
  // re-parented, in the dead shell's group, before a poll records it. The fake CLI runs it in the
  // shell Claude Code would, so on macOS it holds the marker the server's wrapper opens.
  it.effect("stops a job the CLI detached before a poll saw it when the session closes", (ctx) => {
    if (isMacOs && !resourceMonitorBuilt)
      return ctx.skip("macOS finds the job's marker through the resource monitor; build it first.");
    return Effect.gen(function* () {
      const cli = fakeClaudeCli(
        [
          'dir=$(dirname "$0")',
          `perl -e 'setpgrp(0, 0); exec @ARGV' "\${CLAUDE_CODE_SHELL:-/bin/sh}" -c 'nohup sleep 600 > "$1/alive" 2>/dev/null & echo $! > "$1/leftover.pid"' sh "$dir"`,
          // The shell has exited, so the job is already out of the CLI's tree.
          'echo > "$dir/shell-exited"',
          "cat > /dev/null",
        ].join("\n"),
      );
      const dir = NodePath.dirname(cli);
      NodeChildProcess.execFileSync("mkfifo", [NodePath.join(dir, "alive")]);
      NodeChildProcess.execFileSync("mkfifo", [NodePath.join(dir, "shell-exited")]);
      const shellExited = new Promise<void>((resolve) =>
        NodeFS.createReadStream(NodePath.join(dir, "shell-exited"))
          .once("end", () => resolve())
          .resume(),
      );
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          try {
            process.kill(Number(NodeFS.readFileSync(NodePath.join(dir, "leftover.pid"), "utf8")));
          } catch {}
          NodeFS.rmSync(dir, { recursive: true, force: true });
        }),
      );
      const alive = NodeFS.createReadStream(NodePath.join(dir, "alive"));
      const leftoverStarted = new Promise<void>((resolve) => alive.once("open", () => resolve()));
      const leftoverStopped = new Promise<void>((resolve) => alive.once("close", () => resolve()));
      alive.resume();

      const { CLAUDE_CODE_SHELL: _shell, NOLI_CLAUDE_REAL_SHELL: _real, ...env } = process.env;
      const closeOnceTheJobRuns = Effect.gen(function* () {
        const session = yield* openFakeCli(cli, { ...env, SHELL: "/bin/bash" });
        yield* Effect.promise(() => Promise.all([leftoverStarted, shellExited]));
        yield* session.close;
        yield* Effect.promise(() => leftoverStopped);
      });
      yield* isMacOs
        ? monitorHealthy.pipe(
            Effect.andThen(closeOnceTheJobRuns),
            Effect.provide(fdMarkerQueryRunner),
          )
        : closeOnceTheJobRuns.pipe(Effect.provide(realQueryRunner));
    });
  });

  it.effect(
    "keeps the shell's output, stderr and arguments when its wrapper opens the marker",
    () =>
      Effect.sync(() => {
        const dir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "noli-claude-shell-"));
        try {
          const wrapper = NodePath.join(dir, "bash");
          const marker = NodePath.join(dir, "marker");
          NodeFS.writeFileSync(wrapper, CLAUDE_SHELL_WRAPPER, { mode: 0o700 });
          NodeFS.writeFileSync(marker, "");
          const run = (env: Record<string, string>) =>
            NodeChildProcess.spawnSync(
              wrapper,
              [
                "-c",
                'echo "<$1>"; echo err >&2; [ -e /dev/fd/19 ] && echo marked; exit 3',
                "sh",
                "a b",
              ],
              { env: { PATH: process.env.PATH ?? "", ...env }, encoding: "utf8" },
            );
          const opened = run({
            NOLI_CLAUDE_REAL_SHELL: "/bin/bash",
            NOLI_CLAUDE_FD_MARKER: marker,
          });
          assert.deepStrictEqual(
            [opened.stdout, opened.stderr, opened.status],
            ["<a b>\nmarked\n", "err\n", 3],
          );
          const missing = run({
            NOLI_CLAUDE_REAL_SHELL: "/bin/bash",
            NOLI_CLAUDE_FD_MARKER: NodePath.join(dir, "gone"),
          });
          assert.deepStrictEqual([missing.stdout, missing.stderr], ["<a b>\n", "err\n"]);
          // A wrapper named as its own shell exits instead of running itself forever.
          assert.strictEqual(run({ NOLI_CLAUDE_REAL_SHELL: wrapper }).status, 127);
        } finally {
          NodeFS.rmSync(dir, { recursive: true, force: true });
        }
      }),
  );

  it("never hands Claude another server's wrapper as its shell", () => {
    const outer = "/state/run/claude-shell/zsh";
    // A server started from an agent's shell inherits that agent's wrapper and marker.
    const inherited = {
      SHELL: "/bin/zsh",
      CLAUDE_CODE_SHELL: outer,
      NOLI_CLAUDE_REAL_SHELL: "/opt/homebrew/bin/zsh",
      NOLI_CLAUDE_FD_MARKER: "/state/run/claude-shell/cli-outer",
    };
    assert.strictEqual(claudeRealShell(inherited), "/opt/homebrew/bin/zsh");
    assert.deepStrictEqual(claudeShellEnvironment(inherited), {
      SHELL: "/bin/zsh",
      CLAUDE_CODE_SHELL: "/opt/homebrew/bin/zsh",
    });
    assert.deepStrictEqual(
      claudeShellEnvironment(inherited, {
        wrapper: "/inner/run/claude-shell/zsh",
        shell: "/opt/homebrew/bin/zsh",
        marker: "/inner/run/claude-shell/cli-inner",
      }),
      {
        SHELL: "/bin/zsh",
        CLAUDE_CODE_SHELL: "/inner/run/claude-shell/zsh",
        NOLI_CLAUDE_REAL_SHELL: "/opt/homebrew/bin/zsh",
        NOLI_CLAUDE_FD_MARKER: "/inner/run/claude-shell/cli-inner",
      },
    );
    // A user's own shell choice stands, even one Noli does not wrap.
    assert.strictEqual(
      claudeRealShell({ SHELL: "/bin/zsh", CLAUDE_CODE_SHELL: "/usr/local/bin/fish" }),
      "/usr/local/bin/fish",
    );
  });

  const processRow = (pid: number, ppid: number, startedSecond: number) => ({
    pid,
    ppid,
    pgid: pid,
    startTimeSeconds: startedSecond,
  });

  it.effect(
    "stops at exit only what the CLI left running, never a process that took a job's pid",
    () => {
      const orphan = processRow(1300, 1, 1);
      // Unrelated processes take both finished jobs' pids, one in the second its job started.
      const unrelated = [processRow(1100, 1, 2), processRow(1200, 1, 1)];
      const tables = [
        [
          processRow(1000, 10, 0),
          processRow(1001, 1000, 0),
          processRow(1100, 1001, 1),
          processRow(1200, 1001, 1),
          processRow(1300, 1001, 1),
        ],
        [processRow(1000, 10, 0), orphan],
        [processRow(1000, 10, 0), ...unrelated, orphan],
        [...unrelated, orphan],
      ];
      const tracker = makeClaudeDescendantPoll(Effect.sync(() => tables.shift() ?? [])).track(1000);
      return Effect.gen(function* () {
        yield* tracker.refresh;
        yield* tracker.refresh;
        yield* tracker.refresh;
        assert.deepStrictEqual(
          (yield* tracker.leftovers).tracked.map((row) => row.pid),
          [1300],
        );
      });
    },
  );

  it.effect("reads the process table once per poll for every working CLI", () => {
    let reads = 0;
    const descendantPoll = makeClaudeDescendantPoll(
      Effect.sync(() => {
        reads++;
        return [
          processRow(1000, 10, 0),
          processRow(1100, 1000, 1),
          processRow(2000, 10, 0),
          processRow(2100, 2000, 1),
        ];
      }),
    );
    const first = descendantPoll.track(1000);
    const second = descendantPoll.track(2000);
    return Effect.gen(function* () {
      first.work();
      second.work();
      yield* descendantPoll.poll;
      assert.strictEqual(reads, 1);
      assert.deepStrictEqual(
        [...first.tracked.values()].map((row) => row.pid),
        [1100],
      );
      assert.deepStrictEqual(
        [...second.tracked.values()].map((row) => row.pid),
        [2100],
      );
      yield* first.leftovers;
      assert.isTrue(descendantPoll.hasLive());
      // A settled turn reads the table once more, then idles out of polls.
      yield* second.settle;
      assert.strictEqual(reads, 3);
      assert.isFalse(descendantPoll.hasLive());
      yield* descendantPoll.poll;
      assert.strictEqual(reads, 3);
    });
  });

  it.effect("spares LaunchServices .app bundles but still stops other marked macOS jobs", () =>
    Effect.gen(function* () {
      const rows = [
        processRow(4728, 1, 10),
        processRow(4729, 4728, 11),
        processRow(5100, 1, 10),
        processRow(6001, 6000, 10),
        processRow(7000, 1, 10),
      ];
      const marked = rows.filter((row) => [4728, 4729, 5100, 6001].includes(row.pid));
      const select = (comm: string) =>
        spareMacOsAppBundles(rows, marked, () => Effect.succeed(comm));

      const selected = yield* select(
        [" 4728 /Applications/My App.app/Contents/MacOS/My App", " 5100 /usr/local/bin/node"].join(
          "\n",
        ),
      );
      assert.deepStrictEqual(
        selected.map((row) => row.pid),
        [5100, 6001],
      );
      // An unknown executable spares the launchd root, never a job under a live parent.
      const unknown = yield* select("");
      assert.deepStrictEqual(
        unknown.map((row) => row.pid),
        [6001],
      );
    }),
  );

  it("stops what holds the marker only while it is still the process found, with what it started", () => {
    const row = (pid: number, ppid: number, startTimeMicros: number) => ({
      pid,
      ppid,
      pgid: pid,
      startTimeSeconds: Math.floor(startTimeMicros / 1_000_000),
      startTimeMicros,
    });
    const rows = [
      row(100, 1, 5_000_100),
      // Closed the marker, but its parent holds it.
      row(101, 100, 5_000_200),
      // Older than its parent: the pid of a process the job started was reused.
      row(102, 100, 4_000_000),
      // Took a marked job's pid in the same second, after the lookup saw the job.
      row(200, 1, 5_000_900),
      row(201, 200, 5_001_000),
      row(300, 1, 1_000_000),
    ];
    // A pid can be reused while the executables of launchd roots are read.
    assert.deepStrictEqual(
      claudeSameProcesses(
        [row(100, 1, 5_000_100), row(101, 100, 5_000_200)],
        [row(100, 1, 5_000_100), row(101, 1, 5_000_999)],
      ).map((r) => r.pid),
      [100],
    );
    const table = {
      byPid: new Map(rows.map((r) => [r.pid, r])),
      children: Map.groupBy(rows, (r) => r.ppid),
    };
    const found = claudeFdMarkedProcesses(table, [
      { pid: 100, startTimeMicros: 5_000_100 },
      { pid: 200, startTimeMicros: 5_000_300 },
      { pid: 400, startTimeMicros: 5_000_400 },
    ]);
    assert.deepStrictEqual(
      found.map((r) => r.pid),
      [100, 101],
    );
  });

  const rootRefusal =
    "--dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons";

  const startupFailureMessage = (stderr: string) =>
    Effect.gen(function* () {
      const cli = fakeClaudeCli(`printf '%s\\n' '${stderr}' >&2\nexit 1`);
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => NodeFS.rmSync(NodePath.dirname(cli), { recursive: true, force: true })),
      );
      const session = yield* openFakeCli(cli);
      const exit = yield* Stream.runDrain(session.messages).pipe(Effect.exit);
      assert.isTrue(Exit.isFailure(exit));
      return Exit.isFailure(exit)
        ? makeProviderFailure({ cause: exit.cause, class: "transport_error" }).message
        : "";
    });

  // Startup stderr can carry paths, tokens, or settings, so only the known
  // refusal reaches the failure the client shows.
  it.effect("keeps other startup stderr out of the turn failure", () =>
    Effect.gen(function* () {
      const surrounded = yield* startupFailureMessage(
        `token=sk-private-123\n${rootRefusal}\nat /home/private/settings.json`,
      );
      assert.include(surrounded, rootRefusal);
      assert.notInclude(surrounded, "sk-private-123");
      assert.notInclude(surrounded, "/home/private");

      const unknown = yield* startupFailureMessage("token=sk-private-123");
      assert.notInclude(unknown, "sk-private-123");
      // The exit status carries no private text and tells the user the CLI itself died.
      assert.include(unknown, "Claude Code process exited with code 1");

      const missingConversation = yield* startupFailureMessage(
        "No conversation found with session ID: sk-private-123",
      );
      assert.include(missingConversation, "could not find this conversation");
      assert.notInclude(missingConversation, "sk-private-123");
    }).pipe(Effect.provide(realQueryRunner)),
  );

  // What Claude Code writes when the session store behind --resume is gone.
  it.effect("names a resumed conversation Claude Code cannot find", () =>
    Effect.gen(function* () {
      const missing = "No conversation found with session ID: native-session-fake-cli";
      const result = JSON.stringify({
        type: "result",
        subtype: "error_during_execution",
        is_error: true,
        num_turns: 0,
        duration_ms: 0,
        duration_api_ms: 0,
        total_cost_usd: 0,
        usage: {},
        modelUsage: {},
        permission_denials: [],
        errors: [missing],
        session_id: "native-session-fake-cli",
        uuid: "00000000-0000-4000-8000-000000000000",
      });
      const cli = fakeClaudeCli(
        `printf '%s\\n' '${result}'\nprintf '%s\\n' '${missing}' >&2\nexit 1`,
      );
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => NodeFS.rmSync(NodePath.dirname(cli), { recursive: true, force: true })),
      );
      const session = yield* openFakeCli(cli);
      const exit = yield* Stream.runDrain(session.messages).pipe(Effect.exit);
      assert.isTrue(Exit.isFailure(exit));
      if (Exit.isFailure(exit)) {
        assert.include(
          makeProviderFailure({ cause: exit.cause, class: "transport_error" }).message,
          "could not find this conversation",
        );
      }
    }).pipe(Effect.provide(realQueryRunner)),
  );

  // The CLI keeps running its turn after its pipes close, so a server that
  // crashed would leave it working next to the session it resumes. One that ignores
  // TERM needs the KILL, which a `sleep` on a hung PATH entry used to hold off forever.
  it.effect("stops the CLI when the server that started it goes away", () =>
    Effect.gen(function* () {
      const cli = fakeClaudeCli(
        ["trap '' TERM", 'exec /bin/sleep 600 > "$(dirname "$0")/alive"'].join("\n"),
      );
      const dir = NodePath.dirname(cli);
      const shadowSleep = NodePath.join(dir, "bin", "sleep");
      NodeFS.mkdirSync(NodePath.dirname(shadowSleep));
      NodeFS.writeFileSync(shadowSleep, `#!/bin/sh\n: > '${dir}/shadow-slept'\n`, { mode: 0o755 });
      NodeChildProcess.execFileSync("mkfifo", [NodePath.join(dir, "alive")]);
      const child = spawnClaudeProcessGroup({
        command: cli,
        args: [],
        cwd: dir,
        env: { ...process.env, PATH: `${NodePath.dirname(shadowSleep)}:/usr/bin:/bin` },
        // oxlint-disable-next-line effecttsgo/abort-controller-in-effect -- This crash fixture closes pipes itself; aborting on test teardown raises an unrelated process error.
        signal: new AbortController().signal,
      }) as NodeChildProcess.ChildProcess;
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => {
          try {
            signalProcessGroup(child.pid ?? 0, "SIGKILL");
          } catch {}
          NodeFS.rmSync(dir, { recursive: true, force: true });
        }),
      );
      const alive = NodeFS.createReadStream(NodePath.join(dir, "alive"));
      const turnStarted = new Promise<void>((resolve) => alive.once("open", () => resolve()));
      const turnStopped = new Promise<void>((resolve) => alive.once("close", () => resolve()));
      alive.resume();
      yield* Effect.promise(() => turnStarted);

      // A dying server's descriptors close; the kernel would do this for it.
      for (const pipe of child.stdio) pipe?.destroy();
      yield* Effect.promise(() => turnStopped);
      assert.isFalse(NodeFS.existsSync(NodePath.join(dir, "shadow-slept")));
    }),
  );

  // A native cwd makes libuv wait for chdir, which a hung mount stalls with the whole server.
  it.effect("enters the cwd in the child, so a missing one fails the CLI and not the spawn", () =>
    Effect.gen(function* () {
      const cli = fakeClaudeCli('pwd -P > "$(dirname "$0")/cwd"');
      const dir = NodePath.dirname(cli);
      const workspace = NodePath.join(dir, "work space");
      NodeFS.mkdirSync(workspace);
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => NodeFS.rmSync(dir, { recursive: true, force: true })),
      );
      const exitCode = (cwd: string) =>
        Effect.promise(
          () =>
            new Promise<number | null>((resolve) =>
              spawnClaudeProcessGroup({
                command: cli,
                args: [],
                cwd,
                env: process.env,
                signal: new AbortController().signal,
              }).once("exit", resolve),
            ),
        );
      assert.equal(yield* exitCode(workspace), 0);
      assert.equal(
        NodeFS.readFileSync(NodePath.join(dir, "cwd"), "utf8"),
        `${NodeFS.realpathSync(workspace)}\n`,
      );
      assert.equal(yield* exitCode(NodePath.join(dir, "missing")), 125);
    }),
  );

  it.effect("marks the CLI's jobs with its thread and counts it as an agent until it exits", () => {
    let runningAgents = 0;
    let releaseAgent!: () => void;
    const agentReleased = new Promise<void>((resolve) => (releaseAgent = resolve));
    const runner = layerQueryRunner.pipe(
      Layer.provide(
        Layer.effect(
          PortScanner.PortDiscovery,
          Effect.gen(function* () {
            const base = yield* PortScanner.PortDiscovery;
            return {
              ...base,
              trackAgent: () => {
                runningAgents += 1;
                return () => {
                  runningAgents -= 1;
                  releaseAgent();
                };
              },
            };
          }),
        ).pipe(Layer.provide(PortScanner.layerTest)),
      ),
      Layer.provide(
        Layer.succeed(ProviderEventLoggers, { native: undefined, canonical: undefined }),
      ),
      Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
    );
    return Effect.gen(function* () {
      const cli = fakeClaudeCli(
        [
          'dir=$(dirname "$0")',
          `printf '%s %s' "$${PortScanner.AGENT_THREAD_ENV}" "$CLAUDE_CODE_TASK_LIST_ID" > "$dir/thread"`,
          "cat > /dev/null",
        ].join("\n"),
      );
      const dir = NodePath.dirname(cli);
      NodeChildProcess.execFileSync("mkfifo", [NodePath.join(dir, "thread")]);
      yield* Effect.addFinalizer(() =>
        Effect.sync(() => NodeFS.rmSync(dir, { recursive: true, force: true })),
      );
      const threadRead = new Promise<string>((resolve) => {
        let thread = "";
        NodeFS.createReadStream(NodePath.join(dir, "thread"), "utf8")
          .on("data", (chunk) => (thread += chunk))
          .once("end", () => resolve(thread));
      });

      const session = yield* openFakeCli(cli);
      assert.equal(yield* Effect.promise(() => threadRead), "thread-fake-cli thread-fake-cli");
      assert.equal(runningAgents, 1);
      yield* session.close;
      yield* Effect.promise(() => agentReleased);
      assert.equal(runningAgents, 0);
    }).pipe(Effect.provide(runner));
  });
});
