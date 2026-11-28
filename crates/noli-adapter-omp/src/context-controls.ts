import { readFileSync, watch } from "node:fs";
import type { FSWatcher } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

type Model = { provider: string; id: string; contextWindow: number };
type Settings = { revision: number };
type Compaction = { enabled: boolean; thresholdTokens: number; thresholdPercent: number; reserveTokens?: number };
type Session = {
  settings: Settings;
  model?: Model;
  autoCompactionEnabled: boolean;
  setAutoCompactionEnabled(enabled: boolean): void;
  subscribe(listener: (event: { type: string }) => void): () => void;
  addDisposer(dispose: () => void): void;
};
type Context = { agent: { id: string; kind: string }; ui?: { setStatus(key: string, text: string | undefined): void } };
type API = {
  pi: { AgentRegistry: { global(): { get(id: string): { session?: unknown } | undefined } } };
  on(event: string, handler: (event: unknown, context: Context) => void): void;
};
type State = {
  ui?: Context["ui"];
  published?: string;
  refresh(): void;
  dispose(): void;
};
const stateKey = Symbol.for("codes.noli.context-controls.v1");
type OwnedSession = Session & { [stateKey]?: State };

function supportedSession(value: unknown): value is OwnedSession {
  if (!value || typeof value !== "object") return false;
  const session = value as Partial<Session>;
  return !!session.settings && typeof session.setAutoCompactionEnabled === "function" &&
    typeof session.subscribe === "function" && typeof session.addDisposer === "function";
}

export default async function contextControls(pi: API): Promise<void> {
  const root = process.env.NOLI_OMP_SDK_ROOT;
  const directory = process.env.NOLI_BRIDGE_DIR;
  if (!root || !directory) return;
  // Dynamic imports bind to the launcher's certified SDK, not the extension host.
  const { resolveThresholdTokens } = await import(Bun.resolveSync("@oh-my-pi/pi-agent-core/compaction", root)) as {
    resolveThresholdTokens(window: number, settings: Compaction): number;
  };
  const { resolveCompactionMethodOrder } = await import(pathToFileURL(join(root, "src/session/compaction-methods.ts")).href) as {
    resolveCompactionMethodOrder(value: unknown): unknown[];
  };
  const { resolveModelCompactionSettings } = await import(pathToFileURL(join(root, "src/session/model-compaction-threshold.ts")).href) as {
    resolveModelCompactionSettings(settings: Settings, model: Model): Compaction;
  };
  const { cfgExtendedContext, cfgCompactionMethodOrder } = await import(pathToFileURL(join(root, "src/session/context-settings.ts")).href) as {
    cfgCompactionMethodOrder: { get(settings: Settings): unknown };
    cfgExtendedContext: {
      get(settings: Settings): boolean;
      override(settings: Settings, enabled: boolean): void;
      listen(settings: Settings, listener: () => void): () => void;
    };
  };
  const policyPath = join(directory, "context-controls.json");
  const owned = new Set<OwnedSession>();

  const adopt = (_event: unknown, context: Context): void => {
    if (context.agent.kind !== "main") return;
    const session = pi.pi.AgentRegistry.global().get(context.agent.id)?.session;
    if (!supportedSession(session)) throw new Error("The managed OMP SDK does not expose native context controls.");
    if (session[stateKey]) {
      const state = session[stateKey]!;
      if (context.ui && state.ui !== context.ui) {
        if (state.published !== undefined) state.ui?.setStatus("noli.context-limit", undefined);
        state.ui = context.ui;
        state.published = undefined;
      }
      state.refresh();
      return;
    }
    const state = { ui: context.ui } as State;
    let publishedWindow: number | undefined;
    const publish = (): void => {
      const model = session.model;
      publishedWindow = model?.contextWindow;
      let text = "none";
      if (model && model.contextWindow > 0 && session.autoCompactionEnabled !== false) {
        const settings = resolveModelCompactionSettings(session.settings, model);
        if (settings.enabled) text = String(resolveThresholdTokens(model.contextWindow, settings));
      }
      if (!state.ui || state.published === text) return;
      state.published = text;
      state.ui.setStatus("noli.context-limit", text);
    };
    state.refresh = () => {
      let policy: unknown;
      try { policy = JSON.parse(readFileSync(policyPath, "utf8")); }
      catch { /* Missing or invalid policy leaves both native settings untouched. */ }
      if (policy && typeof policy === "object" && !Array.isArray(policy) &&
          "auto_compaction" in policy && typeof policy.auto_compaction === "boolean" &&
          "extended_context" in policy && typeof policy.extended_context === "boolean") {
        // Adoption runs after every tool result as well as at turn boundaries.
        // Do not repeat matching writes, or use the native convenience setter
        // to repopulate an explicitly empty native maintenance-method order.
        if (session.autoCompactionEnabled !== policy.auto_compaction &&
            (!policy.auto_compaction || resolveCompactionMethodOrder(cfgCompactionMethodOrder.get(session.settings)).length > 0)) {
          session.setAutoCompactionEnabled(policy.auto_compaction);
        }
        if (cfgExtendedContext.get(session.settings) !== policy.extended_context) {
          cfgExtendedContext.override(session.settings, policy.extended_context);
        }
      }
      publish();
    };
    const unsubscribe = session.subscribe(event => {
      if (event.type === "model_changed") publish();
    });
    // The certified SDK refits the bound window asynchronously after an Extended
    // Context change and emits no event for same-model window changes. Observe the
    // window only while that refit is pending, with backoff (50 ms doubling to 1 s,
    // at most 30 s); later turns republish on adoption.
    let windowWatcher: Timer | undefined;
    const stopWindowWatcher = (): void => { clearTimeout(windowWatcher); windowWatcher = undefined; };
    const stopExtendedContext = cfgExtendedContext.listen(session.settings, () => {
      publish();
      stopWindowWatcher();
      const before = publishedWindow;
      const deadline = Date.now() + 30_000;
      const poll = (delay: number): void => {
        windowWatcher = setTimeout(() => {
          if (session.model?.contextWindow === before && Date.now() < deadline) { poll(Math.min(delay * 2, 1_000)); return; }
          windowWatcher = undefined;
          publish();
        }, delay);
        windowWatcher.unref();
      };
      poll(50);
    });
    // Dock toggles replace the file atomically, so watch its directory.
    let watcher: FSWatcher | undefined;
    try {
      watcher = watch(directory, (_type, name) => {
        if ((name === null || name === "context-controls.json") && session[stateKey] === state) state.refresh();
      });
      watcher.unref();
    } catch { watcher = undefined; }
    state.dispose = () => {
      if (session[stateKey] !== state) return;
      unsubscribe();
      stopExtendedContext();
      stopWindowWatcher();
      watcher?.close();
      if (state.published !== undefined) state.ui?.setStatus("noli.context-limit", undefined);
      delete session[stateKey];
      owned.delete(session);
    };
    session[stateKey] = state;
    owned.add(session);
    session.addDisposer(state.dispose);
    state.refresh();
  };
  for (const event of ["session_start", "session_switch", "session_branch", "session_tree", "before_agent_start", "tool_result"]) {
    pi.on(event, adopt);
  }
  pi.on("session_shutdown", (_event, context) => {
    if (context.agent.kind !== "main") return;
    for (const session of owned) session[stateKey]?.dispose();
  });
}
