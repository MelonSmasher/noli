// UI convention lint: native titles and local tooltip renderers fragment app styling.
import { Glob } from "bun";
import { parse } from "svelte/compiler";
import { resolve } from "node:path";

const root = resolve(import.meta.dir, "../src");
const failures: string[] = [];
for await (const file of new Glob("**/*.svelte").scan(root)) {
  const source = await Bun.file(resolve(root, file)).text();
  const ast = parse(source, { modern: true });
  function visit(value: unknown) {
    if (!value || typeof value !== "object") return;
    const node = value as Record<string, unknown>;
    if (node.type === "RegularElement") {
      for (const attr of (node.attributes ?? []) as { type: string; name: string; value?: boolean | { type: string; data?: string } | { type: string; data?: string }[]; start: number }[]) {
        if (attr.type !== "Attribute") continue;
        const line = source.slice(0, attr.start).split("\n").length;
        if (attr.name === "title") failures.push(`${file}:${line}: use data-tooltip instead of a native title`);
        const values = Array.isArray(attr.value) ? attr.value : attr.value && typeof attr.value === "object" ? [attr.value] : [];
        if (attr.name === "role" && values.some(v => v.type === "Text" && v.data === "tooltip") && file !== "lib/components/TooltipLayer.svelte") {
          failures.push(`${file}:${line}: reuse TooltipLayer instead of a local tooltip renderer`);
        }
      }
    }
    for (const child of Object.values(node)) {
      if (Array.isArray(child)) child.forEach(visit);
      else if (child && typeof child === "object") visit(child);
    }
  }
  visit(ast);
}
if (failures.length) {
  console.error(failures.join("\n"));
  process.exit(1);
}
console.log("Tooltip conventions passed");
