#!/usr/bin/env bun
// Creates an isolated, instrumented app copy. Never writes to the input repo.
import { cpSync, existsSync, mkdirSync, symlinkSync } from 'node:fs';
import { resolve, join, basename } from 'node:path';
const [sourceArg, destinationArg] = process.argv.slice(2);
if (!sourceArg || !destinationArg) throw new Error('bun prepare.ts <source-app> <new-destination-app>');
const source = resolve(sourceArg), destination = resolve(destinationArg);
if (existsSync(destination)) throw new Error(`Destination already exists: ${destination}`);
mkdirSync(destination, { recursive: true });
cpSync(source, destination, { recursive: true, filter: p => !['node_modules', 'build', '.svelte-kit', 'target'].includes(basename(p)) });
symlinkSync(join(source, 'node_modules'), join(destination, 'node_modules'), 'dir');
const manifest: Record<string, number> = {};
const hit = (name: string) => `(globalThis as typeof globalThis & { __noliBackground: { hit(name: string): void } }).__noliBackground.hit(${JSON.stringify(name)})`;
// Counts and times the call (inclusive, nested calls included). Generic identity type: arguments, `this` and result are unchanged.
const timed = (name: string, target: string, method: string) => `(globalThis as typeof globalThis & { __noliBackground: { timed<F>(name: string, self: object, fn: F): F } }).__noliBackground.timed(${JSON.stringify(name)}, ${target}, ${target}.${method})(`;
async function transform(file: string, fn: (text: string) => string) {
  const path = join(destination, file), before = await Bun.file(path).text(), after = fn(before);
  if (before === after) throw new Error(`No instrumentation anchors found: ${file}`);
  await Bun.write(path, after);
}
function wrap(text: string, prefix: string, target: string, method: string, name: string) {
  let count = 0;
  text = text.replace(new RegExp(`${target.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\.${method}\\(`, 'g'), () => { count++; return timed(name, target, method); });
  manifest[name] = count;
  if (!count) throw new Error(`Expected ${target}.${method} in ${prefix}`);
  return text;
}
function wrapFunction(text: string, file: string, fn: string, name: string) {
  let count = 0;
  text = text.replace(new RegExp(`\\b${fn}\\(`, 'g'), () => {
    count++;
    return `(globalThis as typeof globalThis & { __noliBackground: { timed<F>(name: string, self: object, fn: F): F } }).__noliBackground.timed(${JSON.stringify(name)}, globalThis, ${fn})(`;
  });
  manifest[name] = count;
  if (!count) throw new Error(`Expected ${fn} in ${file}`);
  return text;
}
await transform('src/lib/subagents.svelte.ts', text => {
  const quiet = 'export const CHILD_HISTORY_QUIET_MS = 5000;';
  if (!text.includes(quiet)) throw new Error('Expected CHILD_HISTORY_QUIET_MS in subagents.svelte.ts');
  text = text.replace(quiet, 'export const CHILD_HISTORY_QUIET_MS = (globalThis as typeof globalThis & { __noliPerf?: { children: { persistEveryEvent: boolean } } }).__noliPerf?.children.persistEveryEvent ? 0 : 5000;');
  manifest['children.persistenceControl'] = 1;
  const metadataQuiet = 'export const CHILD_METADATA_QUIET_MS = 5000;';
  if (!text.includes(metadataQuiet)) throw new Error('Expected CHILD_METADATA_QUIET_MS in subagents.svelte.ts');
  text = text.replace(metadataQuiet, 'export const CHILD_METADATA_QUIET_MS = (globalThis as typeof globalThis & { __noliPerf?: { children: { persistEveryTransition: boolean } } }).__noliPerf?.children.persistEveryTransition ? 0 : 5000;');
  manifest['children.lifecycleControl'] = 1;
  for (const [method, name] of [['saveChildMetadata', 'saveMetadata'], ['saveChildHistory', 'saveHistory'], ['loadChildHistory', 'loadHistory']]) {
    text = wrap(text, 'subagents.svelte.ts', 'threadCache', method!, 'children.' + name);
  }
  return wrapFunction(text, 'subagents.svelte.ts', 'readChildHistory', 'children.readHistory');
});
await transform('src/lib/markdown.ts', text => {
  text = wrap(text, 'markdown.ts', '(policy === "provider" ? providerMarked : marked)', 'parse', 'markdown.parse');
  for (const method of ['lexer', 'parser']) text = wrap(text, 'markdown.ts', 'marked', method, 'markdown.' + method);
  text = wrap(text, 'markdown.ts', 'hljs', 'highlight', 'markdown.highlight');
  return wrap(text, 'markdown.ts', 'purify', 'sanitize', 'markdown.sanitize');
});
await transform('src/lib/components/CodeBlock.svelte', text => {
  text = wrap(text, 'CodeBlock.svelte', 'hljs', 'highlight', 'codeblock.highlight');
  return wrap(text, 'CodeBlock.svelte', 'purify', 'sanitize', 'codeblock.sanitize');
});
await transform('src/lib/components/ThreadView.svelte', text => {
  text = wrapFunction(text, 'ThreadView.svelte', 'deriveHistoricalProjection', 'history.project');
  text = wrapFunction(text, 'ThreadView.svelte', 'updateHistoricalProjection', 'history.update');
  text = text.replace(/work\.next\(/g, timed('history.chunk', 'work', 'next'));
  return text.replace(/groupCommunicationRows\(/g, `(globalThis as typeof globalThis & { __noliBackground: { timed<F>(name: string, self: object, fn: F): F } }).__noliBackground.timed("history.group", globalThis, groupCommunicationRows)(`);
});
await transform('src/lib/components/ConversationRows.svelte', text => {
  for (const method of ['setRows', 'estimateRanges', 'slots']) text = wrap(text, 'ConversationRows.svelte', 'layout', method, 'history.' + method);
  return text;
});
await transform('src/lib/store.svelte.ts', text => {
  for (const name of ['inbox', 'projects']) {
    let count = 0;
    text = text.replace(new RegExp(`(get ${name}\\(\\)[^\\n]*\\{)`, 'g'), match => { count++; return `${match}\n    ${hit('store.' + name)};`; });
    text = text.replace(new RegExp(`((?:readonly )?${name}\\s*=\\s*\\$derived\\.by\\(\\(\\)(?:[^=\\n]*)=>\\s*\\{)`, 'g'), match => { count++; return `${match}\n    ${hit('store.' + name)};`; });
    manifest['store.' + name] = count;
    if (count !== 1) throw new Error(`Expected one getter/derived for ${name}, found ${count}; add counter at actual list construction body`);
  }
  // Qualification observes the real store after output application and removal,
  // not merely the synthetic producer; this code exists only in the scratch copy.
  const probe = `(globalThis as typeof globalThis & { __qualifyToolApplied?: Record<string, { updates: number; output: string; ended: number }> })`;
  const outputAnchor = "if (tool) tool.output = ev.output;";
  const endAnchor = "live.running_tools = live.running_tools.filter((t) => t.call_id !== ev.call_id);";
  if (!text.includes(outputAnchor) || !text.includes(endAnchor)) throw new Error("Expected tool application instrumentation anchors");
  text = text.replace(outputAnchor, `${outputAnchor}\n        if (tool) { const applied = ${probe}.__qualifyToolApplied ??= {}; const row = applied[ev.call_id] ??= { updates: 0, output: "", ended: 0 }; row.updates++; row.output = tool.output; }`);
  text = text.replace(endAnchor, `${endAnchor}\n        { const row = ${probe}.__qualifyToolApplied?.[ev.call_id]; if (row) row.ended++; }`);
  return text;
});
await transform('src/lib/components/Sidebar.svelte', text => {
  let count = 0;
  text = text.replace(/(const (\w+) = \$derived\.by\(\(\) => \{)/g, (match, _full, name) => { count++; return `${match}\n    ${hit('sidebar.' + name)};`; });
  text = text.replace(/const (\w+) = \$derived\(([^\n]+)\);/g, (match, name, expression) => {
    if (!['visible', 'active', 'settled', 'snoozed', 'projectByKey', 'machinesWithThreads'].includes(name)) return match;
    count++; return `const ${name} = $derived((${hit('sidebar.' + name)}, ${expression}));`;
  });
  text = text.replace(/groupProjects\(/g, () => { count++; return `(${hit('sidebar.groupProjects')}, groupProjects)(`; });
  manifest.sidebarAnchors = count;
  if (!count) throw new Error('Expected sidebar reconstruction anchors');
  return text;
});
await Bun.write(join(destination, 'background-34-instrumentation.json'), JSON.stringify({ source, destination, manifest }, null, 2));
console.log(JSON.stringify({ destination, manifest, buildCommand: `(cd ${JSON.stringify(destination)} && bun x vite build)` }, null, 2));
