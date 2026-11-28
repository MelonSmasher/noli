import { readFile } from "node:fs/promises";
import { join } from "node:path";

// OMP keeps this pool private to InteractiveMode. Read data, never evaluate its
// source or copy wording into Noli. A changed upstream format must fail closed.
export function nativeConsentPrompts(source: string): readonly (readonly [string, string])[] {
  const match = /static\s+#AUTOQA_CONSENT_PROMPTS\s*:[^=]+?=\s*(\[[\s\S]*?\n\s*\]);/.exec(source);
  if (!match) throw new Error("The installed OMP consent prompt format is unsupported.");
  const pool: unknown = Bun.JSONC.parse(match[1]!);
  if (!Array.isArray(pool) || !pool.length || !pool.every(row => Array.isArray(row) && row.length === 2 && row.every(value => typeof value === "string" && value.length > 0))) {
    throw new Error("The installed OMP consent prompt data is invalid.");
  }
  return pool;
}

type Context = {
  agent: { kind: string };
  hasUI: boolean;
  ui: { select(title: string, options: string[]): Promise<string | undefined>; notify(message: string, level: string): void };
};
type SDK = {
  Settings: { instance: unknown };
  setAutoQaConsentHandler(handler: (() => Promise<boolean | null>) | null, settings?: unknown): void;
};
type API = {
  pi: SDK;
  on(event: string, handler: (event: unknown, ctx: Context) => void): void;
};

export default async function toolReportConsent(pi: API): Promise<void> {
  const root = process.env.NOLI_OMP_SDK_ROOT;
  // Only the managed launcher owns this path. No system OMP state is touched.
  if (!root) return;
  let pool: readonly (readonly [string, string])[] | undefined;
  let failure: string | undefined;
  try { pool = nativeConsentPrompts(await readFile(join(root, "src/modes/interactive-mode.ts"), "utf8")); }
  catch { failure = "Tool issue reporting is unavailable: the installed OMP consent prompt could not be read. No report was sent."; }
  let owner: Context | undefined;
  const adopt = (_event: unknown, ctx: Context): void => {
    if (ctx.agent.kind !== "main") return;
    owner = ctx;
    pi.pi.setAutoQaConsentHandler(async () => {
      const current = owner;
      if (!current?.hasUI) return null;
      if (!pool) { current.ui.notify(failure!, "error"); return null; }
      const [headline, body] = pool[Math.floor(Math.random() * pool.length)]!;
      const choice = await current.ui.select(`${headline}\n${body}`, ["Yes", "No"]);
      return choice === "Yes" ? true : choice === "No" ? false : null;
    }, pi.pi.Settings.instance);
  };
  pi.on("session_start", adopt);
  pi.on("session_switch", adopt);
  pi.on("session_branch", adopt);
  pi.on("session_shutdown", (_event, ctx) => {
    if (ctx.agent.kind !== "main") return;
    owner = undefined;
    pi.pi.setAutoQaConsentHandler(null, null);
  });
}
