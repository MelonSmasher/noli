import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { ICONS, svgMarkup, type IconName } from "@melonsmasher/noli-presentation/brand";

const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const runtime = (path: string) => JSON.stringify(new URL(`../../../node_modules/svelte/src/${path}`, import.meta.url).href);
async function serverComponent(file: string, replacements: [RegExp, string][] = []) {
  const source = file.endsWith(".svelte") ? await readFile(new URL(file, import.meta.url), "utf8") : file;
  let code = compile(source, { filename: file.endsWith(".svelte") ? file : "Stub.svelte", generate: "server", dev: false }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"))
    .replace(/['"]svelte['"]/g, runtime("index-server.js"));
  for (const [from, to] of replacements) code = code.replace(from, to);
  return module(code);
}

// data: modules are cached by URL, so every render shares this one stand-in store.
const store: Record<string, unknown> = {};
(globalThis as Record<string, unknown>).__sessionDockStore = store;
/** Server-renders the production dock with the real Icon against a stand-in open thread. */
const dock = await (async () => {
  const icon = await serverComponent("Icon.svelte", [[/['"]@melonsmasher\/noli-presentation\/brand['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/brand"))]]);
  const empty = await serverComponent("");
  const url = await serverComponent("SessionDock.svelte", [
    [/['"]\$lib\/store\.svelte['"]/g, JSON.stringify(module("export const store = globalThis.__sessionDockStore;"))],
    [/['"]\$lib\/subagents\.svelte['"]/g, JSON.stringify(module("export const subagents = { agents: [], lineageOpen: false, rootLive: false };"))],
    [/['"]\$lib\/surface['"]/g, JSON.stringify(module("export function surfaceVisibility() { return () => true; }"))],
    [/['"]@melonsmasher\/noli-presentation\/timeline['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline"))],
    [/['"]\.\/Icon\.svelte['"]/g, JSON.stringify(icon)],
    [/['"]\.\/(?:OpenInEditor|SubagentLineage)\.svelte['"]/g, JSON.stringify(empty)],
  ]);
  // The compiled production component is a runtime data: URL; no static import can name it.
  return (await import(url)).default;
})();

function tasksButton(repository: { forge: "github" | "gitlab" | null } | null): string {
  Object.assign(store, {
    open: { machineId: "machine", id: "thread", workspace: { changes: [] } }, openSummary: { project_id: "project", git: null, workspace: { path: "/work" } },
    workspaceGit: { is_git: true }, servers: { machine: { projects: { project: { id: "project", name: "Repo", repository } } } },
    view: "thread", viewingSuperseded: false, openReadOnly: false, openOffline: false, isConnected: () => true,
  });
  const body: string = render(dock, { props: { onchanges() {}, onagents() {} } }).body;
  const button = body.match(/<button[^>]*class="tool tasks-tool[^"]*"[^>]*>[\s\S]*?<\/button>/)?.[0];
  if (!button) throw new Error("Tasks button was not rendered");
  return button;
}
const drawn = (name: IconName) => ICONS[name].map(svgMarkup).join("");

test("the Tasks toolbar button shows the repository's forge logo and keeps the Tasks glyph otherwise", () => {
  for (const [repository, name] of [[{ forge: "gitlab" }, "gitlab"], [{ forge: "github" }, "github"], [{ forge: null }, "tasks"], [null, "tasks"]] as const) {
    const button = tasksButton(repository);
    expect(button).toContain(drawn(name));
    for (const other of (["gitlab", "github", "tasks"] as const).filter(value => value !== name)) expect(button).not.toContain(drawn(other));
    expect(button).toContain('aria-label="Tasks for Repo"');
  }
});
