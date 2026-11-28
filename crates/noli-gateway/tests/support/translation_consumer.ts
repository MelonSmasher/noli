// Opt-in test dependency: consume gateway-generated events with the pinned SDK,
// without network access, operator credentials or an active OMP distribution.
// Imports below select the caller's isolated SDK installation at runtime;
// static imports would bind this checkout or the operator's distribution.
import { readFile } from "node:fs/promises";
import { join } from "node:path";

const [root] = process.argv.slice(2);
const packageRoot = join(root, "node_modules/@oh-my-pi/pi-ai");
const manifest = JSON.parse(await readFile(join(packageRoot, "package.json"), "utf8"));
if (manifest.version !== "18.8.2") throw new Error("Expected pi-ai 18.8.2");
globalThis.fetch = (() => { throw new Error("Consumer test forbids network access"); }) as typeof fetch;
globalThis.WebSocket = new Proxy(WebSocket, { construct() { throw new Error("Consumer test forbids WebSocket access"); } });
const { setTransports } = await import(Bun.resolveSync("@oh-my-pi/pi-utils/logger", root));
setTransports({ file: false, console: false });
const { getBundledModel } = await import(Bun.resolveSync("@oh-my-pi/pi-catalog/models", root));
const { processResponsesStream, createInitialResponsesAssistantMessage, convertResponsesAssistantMessage } = await import(join(packageRoot, "src/providers/openai-shared.ts"));
const { AssistantMessageEventStream } = await import(join(packageRoot, "src/utils/event-stream.ts"));
const model = getBundledModel("openai", "gpt-5.4");
if (!model) throw new Error("Missing pinned model");
const frames = JSON.parse(await Bun.stdin.text());
const output = createInitialResponsesAssistantMessage("openai-responses", "openai", model.id);
const stream = new AssistantMessageEventStream();
const history: unknown[] = [];
const events: string[] = [];
const consume = (async () => { for await (const event of stream) events.push(event.type); })();
await processResponsesStream((async function* () { yield* frames; })(), output, stream, model, {
  onOutputItemDone: (item: unknown) => history.push(item),
});
stream.end(output);
await consume;
const replay = convertResponsesAssistantMessage(output, model, 0, new Set(), true);
console.log(JSON.stringify({ output, history, events, replay }));
