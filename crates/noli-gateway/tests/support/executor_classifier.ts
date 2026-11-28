// Executes the actual pinned classifier and OMP fallback resolver, never a
// copied regex or a shape-only substitute. All input comes from Rust encoders.
import { join } from "node:path";
import { readFile } from "node:fs/promises";
const [root] = process.argv.slice(2);
const ai = join(root, "node_modules/@oh-my-pi/pi-ai");
const omp = join(root, "node_modules/@oh-my-pi/pi-coding-agent");
for (const path of [ai, omp]) {
  const manifest = JSON.parse(await readFile(join(path, "package.json"), "utf8"));
  if (manifest.version !== "18.8.2") throw new Error("Expected pinned managed SDK 18.8.2");
}
globalThis.fetch = (() => { throw new Error("Classifier fixture forbids network access"); }) as typeof fetch;
// The SDK root is supplied at runtime and intentionally absent from this
// repository's dependency graph, so static imports cannot select its modules.
const { setTransports } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/logger", root));
setTransports({ file: false, console: false });
const { isUsageLimit } = await import(join(ai, "src/error/flags.ts"));
const { findRetryFallbackCandidates, expandDefaultRetryFallbackChains } = await import(join(omp, "src/session/retry-fallback-chains.ts"));
const fixtures = JSON.parse(await Bun.stdin.text());
const primary = "noli-openai/primary";
const fallback = "noli-anthropic/fallback";
const chains = expandDefaultRetryFallbackChains({ default: [fallback] }, ["title"]);
const model = (provider: string, id: string) => ({ provider, id, api: "openai-responses", name: id, reasoning: false, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 128000, maxTokens: 4096 });
for (const fixture of fixtures) {
  const parsed = JSON.parse(fixture.body);
  for (const error of [{ status: 429, message: fixture.body }, { status: 429, message: parsed.error.message }]) {
    if (!isUsageLimit(error, fixture.api)) throw new Error(`Not a usage limit: ${fixture.api}`);
    const candidates = findRetryFallbackCandidates({ chains, getModelRole: () => primary, modelLookup: { find: model, hasProvider: () => true } }, "title", primary, model("noli-openai", "primary"));
    if (candidates[0]?.raw !== fallback) throw new Error(`Fallback chain not walked: ${fixture.api}`);
  }
}
if (isUsageLimit({ status: 400, message: "Invalid request" })) throw new Error("Invalid input misclassified");
console.log(JSON.stringify({ passed: fixtures.length, sdk: "18.8.2", fallback }));
