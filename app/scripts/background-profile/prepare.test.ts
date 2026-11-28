import { afterEach, expect, test } from "bun:test";
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const roots: string[] = [];
const app = resolve(import.meta.dir, "../..");
const parseTarget = '(policy === "provider" ? providerMarked : marked)';
const files = [
  "src/lib/markdown.ts",
  "src/lib/components/CodeBlock.svelte",
  "src/lib/components/ThreadView.svelte",
  "src/lib/components/ConversationRows.svelte",
  "src/lib/store.svelte.ts",
  "src/lib/components/Sidebar.svelte",
  "src/lib/subagents.svelte.ts",
];

afterEach(async () => {
  for (const root of roots.splice(0)) await rm(root, { recursive: true, force: true });
});

async function fixture() {
  const root = await mkdtemp(join(tmpdir(), "noli-profile-anchors-"));
  roots.push(root);
  const source = join(root, "source"), destination = join(root, "instrumented");
  await mkdir(join(source, "node_modules"), { recursive: true });
  for (const file of files) {
    await mkdir(dirname(join(source, file)), { recursive: true });
    await cp(join(app, file), join(source, file));
  }
  return { source, destination };
}

function prepare(source: string, destination: string) {
  return Bun.spawnSync([process.execPath, join(import.meta.dir, "prepare.ts"), source, destination], { stdout: "pipe", stderr: "pipe" });
}

test("instruments current renderer anchors, including the policy-selected parser", async () => {
  const { source, destination } = await fixture();
  const original = await readFile(join(source, files[0]), "utf8");
  const result = prepare(source, destination);
  expect(result.stderr.toString()).toBe("");
  expect(result.exitCode).toBe(0);
  const { manifest } = JSON.parse(await readFile(join(destination, "background-34-instrumentation.json"), "utf8"));
  expect(manifest["markdown.parse"]).toBe(1);
  expect(manifest["markdown.lexer"]).toBeGreaterThan(0);
  expect(manifest["markdown.parser"]).toBeGreaterThan(0);
  for (const name of ['children.saveMetadata', 'children.saveHistory', 'children.loadHistory', 'children.readHistory', 'history.project', 'history.update']) expect(manifest[name]).toBeGreaterThan(0);
  expect(manifest['children.persistenceControl']).toBe(1);
  expect(manifest['children.lifecycleControl']).toBe(1);
  const instrumented = await readFile(join(destination, files[0]), "utf8");
  expect(instrumented).toContain(`.timed("markdown.parse", ${parseTarget}, ${parseTarget}.parse)(source)`);
  expect(await readFile(join(source, files[0]), "utf8")).toBe(original);
});

test("fails clearly when the policy-selected parse anchor is missing", async () => {
  const { source, destination } = await fixture();
  const markdown = join(source, files[0]);
  await writeFile(markdown, (await readFile(markdown, "utf8")).replace(`${parseTarget}.parse(`, `${parseTarget}.missingParse(`));
  const result = prepare(source, destination);
  expect(result.exitCode).not.toBe(0);
  expect(result.stderr.toString()).toContain(`Expected ${parseTarget}.parse in markdown.ts`);
});

test("fails rather than reporting false zero child work when an anchor disappears", async () => {
  const { source, destination } = await fixture();
  const subagents = join(source, "src/lib/subagents.svelte.ts");
  await writeFile(subagents, (await readFile(subagents, "utf8")).replaceAll("threadCache.saveChildMetadata(", "threadCache.missingMetadata("));
  const result = prepare(source, destination);
  expect(result.exitCode).not.toBe(0);
  expect(result.stderr.toString()).toContain("Expected threadCache.saveChildMetadata in subagents.svelte.ts");
});
