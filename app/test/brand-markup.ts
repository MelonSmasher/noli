// Server-renders the production brand components and returns their markup by
// name. `brand-markup.test.ts` compares this against markup captured before
// the brand geometry moved into @melonsmasher/noli-presentation, so the
// fixture is the pre-move reference for every icon, logo state, effort rank,
// spinner frame, task glyph state and provider mark.
import { readFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const appRoot = new URL("../", import.meta.url);
const lib = new URL("src/lib/", appRoot);
const dataModule = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const svgDataUrl = (svg: string) => `data:image/svg+xml,${encodeURIComponent(svg)}`;

/** Points one import of a compiled component at something a data: module can load. */
async function resolveImport(specifier: string, component: URL): Promise<string> {
  if (specifier.endsWith(".css")) return dataModule("");
  // Vite inlines these small marks as data: URLs in production builds.
  if (specifier.endsWith(".svg")) {
    const file = new URL(specifier.replace(/^\$lib\//, ""), specifier.startsWith("$lib/") ? lib : component);
    return dataModule(`export default ${JSON.stringify(svgDataUrl(await readFile(file, "utf8")))};`);
  }
  if (specifier.endsWith(".svelte")) throw new Error(`nested component import ${specifier} is not stubbed`);
  if (specifier.startsWith("$lib/")) return pathToFileURL(Bun.resolveSync(`./${specifier.slice(5)}`, lib.pathname)).href;
  if (specifier.startsWith(".")) return pathToFileURL(Bun.resolveSync(specifier, new URL(".", component).pathname)).href;
  return pathToFileURL(Bun.resolveSync(specifier, appRoot.pathname)).href;
}

/** Compiles a production component for the server and loads it from a data: URL. */
async function component(path: string) {
  const file = new URL(path, lib);
  const compiled = compile(await readFile(file, "utf8"), { filename: path.split("/").pop()!, generate: "server", dev: false }).js.code;
  const specifiers = [...new Set([...compiled.matchAll(/\b(?:from|import)\s*(["'])([^"']+)\1/g)].map(match => match[2]!))];
  let code = compiled;
  for (const specifier of specifiers) {
    const target = await resolveImport(specifier, file);
    code = code.replace(new RegExp(`(["'])${specifier.replace(/[.*+?^${}()|[\]\\/$]/g, "\\$&")}\\1`, "g"), JSON.stringify(target));
  }
  // The compiled component is a runtime data: URL; no static import can name it.
  return (await import(dataModule(code))).default;
}

/** Hydration markers and serializer details are not part of the drawn markup. */
function canonical(markup: string): string {
  return markup
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/<([a-zA-Z][\w-]*)((?:\s[^<>]*?)?)\s*><\/\1>/g, "<$1$2/>")
    .trim();
}

const ICON_NAMES = [
  "laptop", "apple", "linux", "windows", "remote", "server", "folder", "book-open", "database", "folder-git", "link",
  "github", "gitlab", "plus", "refresh", "settle", "unsettle", "archive", "hard-drive", "restore", "trash", "terminal",
  "ghost", "gear", "chart", "pr", "branch", "warn", "up", "pause", "clock", "play", "x", "worktree", "cloud", "network",
  "shield", "chevron", "check", "search", "star", "star-filled", "list", "list-plus", "pencil", "grip", "tasks", "layers",
  "wand", "expand", "walk", "pi", "sort", "gauge", "brain", "sun", "moon", "monitor", "palette", "download", "chat",
  "cloud-off", "split", "maximize", "minimize",
] as const;
const EFFORT_LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
const TASK_STATUSES = ["pending", "in_progress", "completed", "blocked", "abandoned"] as const;
const PROVIDERS = [
  "anthropic", "claude", "open_ai", "openai", "codex", "codex_device", "gemini", "google_gemini", "gemini_cli", "antigravity",
  "xai", "kimi", "kimi_ai", "meta", "devin", "cursor", "opencode", "opencode_go", "opencode_zen_·_pay_as_you_go",
  "opencode_go_·_subscription", "unknown",
] as const;

/** Decodes the omp-progress mask of every spinner frame (and the static first-paint mask) from app.css. */
async function spinnerMasks(): Promise<Record<string, string>> {
  const css = await readFile(new URL("../src/app.css", import.meta.url), "utf8");
  const decode = (rule: string) => {
    const masks = [...rule.matchAll(/url\("data:image\/svg\+xml,([^"]+)"\)/g)].map(match => canonical(decodeURIComponent(match[1]!)));
    if (masks.length !== 2 || masks[0] !== masks[1]) throw new Error("each spinner rule sets one mask for both prefixes");
    return masks[0]!;
  };
  const out: Record<string, string> = { "spinner/first-paint": decode(css.match(/\.spinner::before \{([^}]+)\}/)![1]!) };
  const keyframes = css.match(/@keyframes omp-progress \{([\s\S]*?)\n\}/)![1]!;
  for (const [frame, rule] of [...keyframes.matchAll(/([^{}]+)\{([^}]+)\}/g)].entries()) {
    out[`spinner/${frame} (${rule[1]!.trim()})`] = decode(rule[2]!);
  }
  return out;
}

/** Inlined provider marks are compared as their decoded SVG, without file comments. */
function decodeMarkMask(markup: string): string {
  return markup.replace(/url\(&quot;data:image\/svg\+xml,([^&]*)&quot;\)/g, (_, encoded: string) => `url(${canonical(decodeURIComponent(encoded))})`);
}

export async function brandMarkup(): Promise<Record<string, string>> {
  const [Icon, NoliLogo, ThinkingEffort, TaskGlyph, ProviderMark] = await Promise.all([
    component("components/Icon.svelte"),
    component("components/brand/NoliLogo.svelte"),
    component("components/ThinkingEffort.svelte"),
    component("components/TaskGlyph.svelte"),
    component("components/gateway/ProviderMark.svelte"),
  ]);
  const out: Record<string, string> = {};
  for (const name of ICON_NAMES) out[`icon/${name}`] = canonical(render(Icon, { props: { name } }).body);
  for (const variant of ["mark", "wordmark"] as const) {
    for (const working of [false, true]) {
      out[`logo/${variant}/${working ? "working" : "idle"}`] = canonical(render(NoliLogo, { props: { variant, working } }).body);
    }
  }
  for (const [rank, level] of EFFORT_LEVELS.entries()) {
    out[`effort/${rank} (${level})`] = canonical(render(ThinkingEffort, { props: { level } }).body);
  }
  Object.assign(out, await spinnerMasks());
  for (const status of TASK_STATUSES) out[`task-glyph/${status}`] = canonical(render(TaskGlyph, { props: { status } }).body);
  for (const provider of PROVIDERS) {
    out[`provider/${provider}`] = decodeMarkMask(canonical(render(ProviderMark, { props: { provider, label: provider } }).body));
  }
  return out;
}
