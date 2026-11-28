import { expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import modelMetadata from "../src/model-metadata";

// Uses the caller's disposable SDK, never the operator's installed profile.
const root = process.env.NOLI_OMP_SDK_ROOT;
test.skipIf(!root)("retained helper models serialize discovered output controls without changing foreign routes", async () => {
  const load = (name: string) => import(Bun.resolveSync(name, root!));
  const [{ ModelRegistry }, { Settings }, { AuthStorage }, { streamSimple }] = await Promise.all([
    load("@oh-my-pi/pi-coding-agent/config/model-registry"),
    load("@oh-my-pi/pi-coding-agent/config/settings"),
    load("@oh-my-pi/pi-coding-agent/session/auth-storage"),
    load("@oh-my-pi/pi-ai"),
  ]);
  const directory = mkdtempSync(join(tmpdir(), "noli-helper-metadata-"));
  const previous = process.env.NOLI_BRIDGE_DIR;
  const received: Array<{ body: Record<string, unknown>; headers: Headers }> = [];
  const fetch = async (request: Request) => {
    received.push({ body: await request.json(), headers: request.headers });
    return Response.json({ error: { message: "synthetic non-retryable rejection" } }, { status: 400 });
  };
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch });
  const foreign = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch });
  const auth = await AuthStorage.create(join(directory, "agent.db"));
  try {
    const origin = `http://127.0.0.1:${server.port}`;
    const model = { id: "native", name: "Native fixture", reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 8192, maxTokens: 512 };
    const config = { baseUrl: origin + "/v1", api: "openai-responses", models: [model, { ...model, id: "metered" }] };
    writeFileSync(join(directory, "gateway-providers.json"), JSON.stringify({ providers: {
      "noli-fixture": { ...config, baseUrl: origin, native_metadata: {
        native: { omitMaxOutputTokens: true, toolMode: "direct" }, metered: { omitMaxOutputTokens: false },
      } },
    } }));
    const registry = new ModelRegistry(auth, join(directory, "models.yml"), { settings: Settings.isolated({ enabledModels: ["noli-*/*"] }) });
    registry.registerProvider("noli-fixture", { ...config, apiKey: "synthetic-first" }, "metadata");
    const retained = registry.getAvailable().find((candidate: { id: string }) => candidate.id === "native");
    const metered = registry.getAvailable().find((candidate: { id: string }) => candidate.id === "metered");
    // A stale true value must be reset by explicitly advertised false metadata.
    metered.omitMaxOutputTokens = true;
    registry.registerProvider("noli-foreign", { ...config, apiKey: "synthetic-foreign" }, "foreign");
    const foreignProvider = registry.find("noli-foreign", "native");
    const foreignOrigin = { ...retained, baseUrl: `http://127.0.0.1:${foreign.port}/v1` };
    registry.registerProvider("noli-fixture", { ...config, apiKey: "synthetic-renewed" }, "metadata");
    type Handler = Parameters<Parameters<typeof modelMetadata>[0]["on"]>[1];
    const handlers = new Map<string, Handler>();
    process.env.NOLI_BRIDGE_DIR = directory;
    modelMetadata({ on: (event, handler) => { handlers.set(event, handler); } });
    const context = { modelRegistry: registry, model: registry.find("noli-fixture", "metered") };
    handlers.get("session_start")!(undefined, context);
    handlers.get("context")!(undefined, context);
    for (const [selected, omitted, bearer] of [
      [retained, true, "synthetic-renewed"],
      [metered, false, "synthetic-renewed"],
      [foreignProvider, false, "synthetic-foreign"],
      [foreignOrigin, false, "synthetic-renewed"],
    ] as const) {
      await streamSimple(selected, { messages: [{ role: "user", content: "exact helper prompt", timestamp: 1 }],
        tools: [{ name: "fixture_tool", description: "Retained helper tool", parameters: { type: "object", properties: {} } }] }, {
        apiKey: registry.resolver(selected, "helper-session"), sessionId: "helper-session",
      }).result();
      const request = received.at(-1)!;
      expect(Object.hasOwn(request.body, "max_output_tokens")).toBe(!omitted);
      if (!omitted) expect(request.body.max_output_tokens).toBe(512);
      expect(request.headers.get("authorization")).toBe(`Bearer ${bearer}`);
      expect(JSON.stringify(request.body.input)).toContain("exact helper prompt");
      expect((request.body.tools as Array<{ type: string; name: string }>).map(tool => [tool.type, tool.name])).toEqual([["function", "fixture_tool"]]);
    }
    // A later child/factory sharing this registry supplies the latest manifest;
    // the retained helper must not remain pinned to the first factory's flags.
    writeFileSync(join(directory, "gateway-providers.json"), JSON.stringify({ providers: {
      "noli-fixture": { ...config, baseUrl: origin, native_metadata: { native: { omitMaxOutputTokens: false } } },
    } }));
    const childHandlers = new Map<string, Handler>();
    modelMetadata({ on: (event, handler) => { childHandlers.set(event, handler); } });
    childHandlers.get("session_start")!(undefined, context);
    handlers.get("context")!(undefined, { ...context, model: retained });
    await streamSimple(retained, { messages: [{ role: "user", content: "next helper prompt", timestamp: 2 }] }, {
      apiKey: registry.resolver(retained, "next-helper-session"), sessionId: "next-helper-session",
    }).result();
    expect(received.at(-1)!.body.max_output_tokens).toBe(512);
    expect(received.at(-1)!.headers.get("authorization")).toBe("Bearer synthetic-renewed");
  } finally {
    if (previous === undefined) delete process.env.NOLI_BRIDGE_DIR; else process.env.NOLI_BRIDGE_DIR = previous;
    auth.close(); server.stop(true); foreign.stop(true); rmSync(directory, { recursive: true, force: true });
  }
});
