// Isolated registration/listing against pinned OMP 18.8.2; never reads a user profile.
import assert from "node:assert/strict";
import { join } from "node:path";

const [root] = process.argv.slice(2);
const pkg = join(root, "node_modules/@oh-my-pi/pi-coding-agent");
assert.equal((await Bun.file(join(pkg, "package.json")).json()).version, "18.8.2");
globalThis.fetch = (() => { throw new Error("Network forbidden in custom endpoint consumer"); }) as typeof fetch;
const { setTransports } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/logger", root));
// Module roots are runtime-selected to avoid the operator's SDK/profile.
setTransports({ file: false, console: false });
const { AuthStorage } = await import(join(pkg, "src/session/auth-storage.ts"));
const { ModelRegistry } = await import(join(pkg, "src/config/model-registry.ts"));
const auth = await AuthStorage.create(join(process.cwd(), "auth.db"));
const registry = new ModelRegistry(auth, join(process.cwd(), "models.yml"), { ignoreLocalModelConfig: true });
const { DEFAULT_COMPACTION_SETTINGS, resolveThresholdTokens, shouldCompact } = await import(Bun.resolveSync("@oh-my-pi/pi-agent-core/compaction", root));
const { computeCompactionBoundaries } = await import(Bun.resolveSync("@oh-my-pi/pi-tui/status-line/context-usage", root));
const base = { id: "custom-endpoint-fixture", name: "Custom endpoint", reasoning: false, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } };
registry.registerProvider("noli-null-probe", { baseUrl: "http://127.0.0.1:1/v1", api: "openai-completions", apiKey: "nonsecret-test", models: [{ ...base, contextWindow: null, maxTokens: null }] });
const probe = registry.getAll().find((model: { provider: string }) => model.provider === "noli-null-probe");
assert(probe);
console.log(JSON.stringify({ nullRegistration: { contextWindow: probe.contextWindow, maxTokens: probe.maxTokens } }));
assert.equal(probe.contextWindow, 128000);
assert.equal(probe.maxTokens, 16384);
const input = await Bun.stdin.text();
if (input.trim()) {
  const { providers } = JSON.parse(input);
  for (const [name, config] of Object.entries(providers)) {
    const provider = config as { api: string; models: unknown[] };
    registry.registerProvider(name, { ...provider, baseUrl: "http://127.0.0.1:1/v1", apiKey: "nonsecret-test" });
    const models = registry.getAll().filter((model: { provider: string }) => model.provider === name);
    assert.equal(models.length, provider.models.length);
    for (const model of models) {
      assert.equal(model.contextWindow, 128000);
      assert.equal(model.maxTokens, 16384);
      assert(Number.isFinite(100 / model.contextWindow));
      const threshold = resolveThresholdTokens(model.contextWindow, DEFAULT_COMPACTION_SETTINGS);
      assert(Number.isFinite(threshold) && threshold > 0 && threshold < model.contextWindow);
      assert.equal(shouldCompact(threshold + 1, model.contextWindow, DEFAULT_COMPACTION_SETTINGS), true);
      assert.equal(shouldCompact(threshold - 1, model.contextWindow, DEFAULT_COMPACTION_SETTINGS), false);
      const meter = computeCompactionBoundaries(DEFAULT_COMPACTION_SETTINGS, model.contextWindow);
      assert(meter && Number.isFinite(meter.thresholdPercent) && meter.thresholdPercent > 0);
    }
  }
  console.log("CUSTOM_ENDPOINT_SDK_OK");
}
