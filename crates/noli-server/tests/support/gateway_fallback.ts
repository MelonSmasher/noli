// Actual Gateway HTTP bodies replay through the certified native PIAI consumers.
import { readFile } from "node:fs/promises";
import { join } from "node:path";

const [root] = process.argv.slice(2);
const ai = join(root, "node_modules/@oh-my-pi/pi-ai");
const omp = join(root, "node_modules/@oh-my-pi/pi-coding-agent");
for (const path of [ai, omp]) {
  if (JSON.parse(await readFile(join(path, "package.json"), "utf8")).version !== "18.8.2") throw new Error("Expected certified SDK 18.8.2");
}
// Static imports would bind the checkout, not the caller-selected isolated SDK.
const { setTransports } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/logger", root));
setTransports({ file: false, console: false });
const { streamSimple } = await import(join(ai, "src/index.ts"));
const { isUsageLimit } = await import(join(ai, "src/error/flags.ts"));
const { Settings } = await import(join(omp, "src/config/settings.ts"));
const { buildModel } = await import(Bun.resolveSync("@oh-my-pi/pi-catalog/build", root));
const { getRetryFallbackChains, resolveRetryFallbackChainKey, findRetryFallbackCandidates } = await import(join(omp, "src/session/retry-fallback-chains.ts"));
const fixtures = JSON.parse(await Bun.stdin.text());
const primary = "noli-fixture/primary", fallback = "noli-fixture/secondary", last = "noli-fixture/last";
const settings = Settings.isolated({ modelRoles: { default: primary, title: primary }, retry: { fallbackChains: { default: [fallback, last] }, usageAwareFallback: false, waitForUsageReset: false, maxRetries: 2 } });
const base = { name: "Fixture", provider: "noli-fixture", reasoning: false, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 8192, maxTokens: 512, baseUrl: "http://127.0.0.1:1" };
let captured = 0;
const attempts: Record<string, number> = {};
const quotaAttempts: Record<string, number> = {};
for (const fixture of fixtures) {
  const before = captured;
  const model = buildModel({ ...base, id: "primary", api: fixture.api });
  const events = streamSimple(model, { messages: [{ role: "user", content: "hello", timestamp: Date.now() }] }, {
    apiKey: "fixture-only",
    preferWebsockets: false,
    fetch: async () => { captured++; return new Response(fixture.body, { status: 429, headers: { "content-type": "application/json", "retry-after": fixture.retry_after } }); },
  });
  const result = await events.result();
  if (result.stopReason !== "error" || isUsageLimit(result, fixture.api) !== fixture.usage_limit) throw new Error(`Native consumer misclassified Gateway pool reason: ${fixture.api}: ${JSON.stringify({ expected: fixture.usage_limit, stopReason: result.stopReason, errorMessage: result.errorMessage, errorStatus: result.errorStatus })}`);
  if (!fixture.usage_limit) {
    attempts[fixture.api] = captured - before;
    continue;
  }
  const context = { chains: getRetryFallbackChains(settings), getModelRole: role => settings.getModelRole(role), modelLookup: { find: (_provider, id) => buildModel({ ...base, id, api: fixture.api }), hasProvider: () => true } };
  const key = resolveRetryFallbackChainKey(context, primary, model, "title");
  if (key !== "title") throw new Error("Role did not inherit unified default fallback chain");
  const first = findRetryFallbackCandidates(context, key, primary, model);
  if (JSON.stringify(first.map(candidate => candidate.raw)) !== JSON.stringify([fallback, last])) throw new Error("Fallback order changed");
  const next = findRetryFallbackCandidates(context, key, fallback, context.modelLookup.find("noli-fixture", "secondary"));
  if (next.length !== 1 || next[0].raw !== last) throw new Error("Fallback chain did not advance");
  quotaAttempts[fixture.api] = captured - before;
}
if (isUsageLimit({ status: 400, message: "Invalid request" })) throw new Error("Invalid-input fallback");
console.log(JSON.stringify({ sdk: "18.8.2", passed: fixtures.length, captured, attempts, quotaAttempts }));
