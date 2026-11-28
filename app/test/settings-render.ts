// Server-renders components built on the settings layout primitives. The primitives are compiled
// from source; Icon and MixedSetting are stand-ins that echo their props, since tests assert the
// primitives' markup, not icon artwork or the scope store.
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";

const settings = new URL("../src/lib/components/settings/", import.meta.url);
const runtime = (path: string) => JSON.stringify(new URL(`../node_modules/svelte/src/${path}`, import.meta.url).href);
export const dataModule = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;

/** Compiles a component (a URL or inline source) for the server, rewriting imports as given. */
export async function serverComponent(file: URL | string, replacements: [RegExp, string][] = []): Promise<string> {
  const source = file instanceof URL ? await readFile(file, "utf8") : file;
  let code = compile(source, { filename: file instanceof URL ? file.pathname : "Harness.svelte", generate: "server", dev: false }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, runtime("internal/server/index.js"))
    .replace(/['"]svelte['"]/g, runtime("index-server.js"));
  for (const [from, to] of replacements) code = code.replace(from, to);
  return dataModule(code);
}

const PRIMITIVES = ["Page", "Section", "Group", "Row", "Empty", "Loading", "Notice", "StatusChip"] as const;
let compiled: Promise<[RegExp, string][]> | undefined;

/**
 * Import rewrites that point every `Settings*.svelte` primitive import (from any directory) at the
 * compiled primitive. Pass them to `serverComponent` for a component that uses the primitives.
 */
export function primitiveImports(): Promise<[RegExp, string][]> {
  compiled ??= (async () => {
    const icon = await serverComponent(`<script lang="ts">let { name } = $props();</script><i data-icon={name}></i>`);
    const mixed = await serverComponent(`<script lang="ts">let { path } = $props();</script><span data-mixed={path}></span>`);
    const iconImport: [RegExp, string] = [/['"]\.\.\/Icon\.svelte['"]/g, JSON.stringify(icon)];
    // The loading kit's placeholder has no imports; primitives reach it as ../loading/Skeleton.svelte.
    const skeletonImport: [RegExp, string] = [/['"]\.\.\/loading\/Skeleton\.svelte['"]/g, JSON.stringify(await serverComponent(new URL("../loading/Skeleton.svelte", settings)))];
    const urls: Record<string, string> = {};
    // Group has no imports; Section needs Group; the rest need only the stand-ins.
    urls.Group = await serverComponent(new URL("SettingsGroup.svelte", settings));
    for (const name of PRIMITIVES.filter(name => name !== "Group")) {
      urls[name] = await serverComponent(new URL(`${name === "StatusChip" ? "" : "Settings"}${name}.svelte`, settings), [
        iconImport,
        skeletonImport,
        [/['"]\.\/SettingsGroup\.svelte['"]/g, JSON.stringify(urls.Group)],
        [/['"]\.\/MixedSetting\.svelte['"]/g, JSON.stringify(mixed)],
      ]);
    }
    return PRIMITIVES.map(name => [new RegExp(`['"](?:\\.{1,2}/)+(?:settings/)?${name === "StatusChip" ? "" : "Settings"}${name}\\.svelte['"]`, "g"), JSON.stringify(urls[name])] as [RegExp, string]);
  })();
  return compiled;
}

/** Drops Svelte's hydration comments, scoping classes and inter-tag whitespace, for readable assertions. */
export function normalizeMarkup(html: string): string {
  return html.replace(/<!--[^>]*-->/g, "")
    .replace(/ class="([^"]*?) ?svelte-[a-z0-9]+"/g, ' class="$1"')
    .replace(/ class=""/g, "").replace(/>\s+</g, "><").replace(/\s+<\//g, "</");
}
