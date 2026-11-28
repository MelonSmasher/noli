// Opt-in capture-only test against the certified SDK. No operator profile,
// credentials, network, or persistent files are used.
import { readFile } from "node:fs/promises";
import { join } from "node:path";

const [root] = process.argv.slice(2);
const packageRoot = join(root, "node_modules/@oh-my-pi/pi-ai");
const manifest = JSON.parse(await readFile(join(packageRoot, "package.json"), "utf8"));
if (manifest.version !== "18.8.2") throw new Error("Expected pi-ai 18.8.2");
globalThis.fetch = (() => { throw new Error("Catalog consumer forbids network access"); }) as typeof fetch;
globalThis.WebSocket = new Proxy(WebSocket, { construct() { throw new Error("Catalog consumer forbids WebSocket access"); } });
const { setTransports } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/logger", root));
setTransports({ file: false, console: false });
// Imports select the caller's isolated SDK installation at runtime; static
// imports would bind this checkout or the operator's installed distribution.
const { streamSimple } = await import(join(packageRoot, "src/index.ts"));
const { buildModel } = await import(Bun.resolveSync("@oh-my-pi/pi-catalog/build", root));
const { getSupportedEfforts } = await import(join(root, "node_modules/@oh-my-pi/pi-catalog/src/model-thinking.ts"));
const { projections, budgetOnly } = JSON.parse(await Bun.stdin.text());
const nativeOnly = buildModel({ ...budgetOnly, api: "google-generative-ai", provider: "noli-gemini", baseUrl: "http://127.0.0.1:1" });
if (nativeOnly.reasoning || getSupportedEfforts(nativeOnly).length !== 0) {
  throw new Error("SDK materialization advertised unsupported Antigravity named efforts");
}
// sdk.ts:4268 obtains these defaults from the session's global settings.
// The SDK's direct-stream defaults differ at low effort; exercise both paths.
const sessionBudgets = { minimal: 1024, low: 2048, medium: 8192, high: 16384, xhigh: 32768, max: 32768 };
const captures: unknown[][] = [];
for (const projection of projections) {
  const provider = projection.providers["noli-anthropic"];
  const model = buildModel({ ...provider.models[0], api: provider.api, provider: "noli-anthropic", baseUrl: "http://127.0.0.1:1" });
  if (provider.models[0].thinking.effortBudgets !== undefined) throw new Error("Anthropic projection includes an ignored field");
  const requests: unknown[] = [];
  for (const thinkingBudgets of [undefined, sessionBudgets]) {
    for (const effort of model.thinking.efforts) {
      for (const maxTokens of [undefined, 8000]) {
        let captured: unknown;
        const fetch = async (_url: unknown, init: RequestInit) => {
          if (captured !== undefined) throw new Error("Unexpected SDK retry");
          captured = JSON.parse(String(init.body));
          return new Response(JSON.stringify({ error: { type: "invalid_request_error", message: "offline capture" } }), {
            status: 400, headers: { "content-type": "application/json" },
          });
        };
        const events = streamSimple(model, {
          messages: [{ role: "user", content: "hello", timestamp: Date.now() }],
        }, { reasoning: effort, thinkingBudgets, apiKey: "test-only", maxTokens, fetch });
        await events.result();
        if (captured === undefined) throw new Error(`Missing request for ${effort}`);
        requests.push(captured);
      }
    }
  }
  captures.push(requests);
}
console.log(JSON.stringify(captures));
