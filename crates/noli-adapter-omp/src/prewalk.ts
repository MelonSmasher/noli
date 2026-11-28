import { readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

// Noli owns the desired policy; the certified native coordinator owns the
// todo gate, implementation-action detection and one-shot model handoff.
type Policy = { enabled: boolean; target: string; revision: string; thinking: string | null };
type Model = { provider: string; id: string; name?: string };
type Settings = { revision: number; getModelRole(role: string): string | undefined };
type Setting<T> = {
  get(settings: Settings): T;
  provenance(settings: Settings): string;
  override(settings: Settings, value: T): void;
  clearOverride(settings: Settings): void;
};
type Resolution = { model?: Model; thinkingLevel?: string; warning?: string; matchedPatternIndex?: number };
type Resolver = {
  resolveModelRoleValue(selector: string, models: Model[], options: { settings: Settings }): Resolution;
  resolveConfiguredModelPatterns(selector: string, settings: Settings): string[];
  parseModelPattern(selector: string, models: Model[]): Resolution;
};
type Selection = { model: Model; thinkingLevel?: string };
type Receipt = { revision: string; phase: "pending" | "consumed"; implementation: { provider: string; id: string }; thinkingLevel?: string };
type Session = {
  settings: Settings;
  model?: Model;
  configuredThinkingLevel(): string | undefined;
  setModelTemporary(model: Model, thinkingLevel?: string, options?: { ephemeral?: boolean }): Promise<void>;
  setThinkingLevel(level: string | undefined): void;
  modelRegistry: { getAvailable(): Model[] };
  scopedModels: readonly { model: Model }[];
  isBusyForSnapshot: boolean;
  isSessionTransitioning: boolean;
  hasAdmittedSubmission: boolean;
  isDisposed: boolean;
  isAborting: boolean;
  queuedMessageCount: number;
  isRunActive: boolean;
  wakeSources: { readonly jobs: readonly string[]; readonly agents: readonly string[]; readonly queued: boolean } | undefined;
  waitForRunEnd(): Promise<void>;
  waitForSessionTransition(): Promise<void>;
  getAvailableModels(): Model[];
  armPrewalk(model: Model, thinkingLevel?: string): boolean;
  disarmPrewalk(): void;
  getPrewalkState(): { target: Model; thinkingLevel?: string } | undefined;
  sessionManager: {
    getSessionId(): string;
    getBranch(): { type: string; customType?: string; data?: unknown }[];
    appendCustomEntry(customType: string, data: unknown): string;
  };
  subscribe(handler: (event: { type: string; source?: string; level?: string; message?: string }) => void): () => void;
  agent: {
    addBeforeModelCall(handler: () => { stop: true; reason: string } | undefined): () => void;
  };
  emitNotice(level: "info" | "warning" | "error", message: string, source: string): void;
  addDisposer(dispose: () => void): void;
};
type Context = { agent: { id: string; kind: string }; ui: { setStatus(key: string, text: string | undefined): void } };
type API = {
  pi: { AgentRegistry: { global(): { get(id: string): { session?: unknown } | undefined } } };
  on(event: string, handler: (event: unknown, context: Context) => void | Promise<void>): void;
};
type State = { id: string; adopt(fresh: boolean, newSession?: boolean): Promise<void>; dispose(): void };
const stateKey = Symbol.for("codes.noli.prewalk.v1");
type OwnedSession = Session & { [stateKey]?: State };
const receiptType = "noli.prewalk";
const roleSelector = /^@[A-Za-z0-9_-]+$/;
const managedSelector = /^noli-[^/\s,]+\/[^\s,]+$/;
const pollMilliseconds = 500;

function policyFromJSON(source: string): Policy {
  if (Buffer.byteLength(source) > 16 * 1024) throw new Error("the private prewalk policy is too large");
  let value: unknown;
  try { value = JSON.parse(source); }
  catch { throw new Error("the private prewalk policy is not valid JSON"); }
  if (!value || typeof value !== "object" || Array.isArray(value) ||
      Object.keys(value).length !== 4 || !("enabled" in value) || typeof value.enabled !== "boolean" ||
      !("thinking" in value) || (value.thinking !== null && (typeof value.thinking !== "string" || !/^(auto|off|minimal|low|medium|high|xhigh)$/.test(value.thinking))) ||
      !("target" in value) || typeof value.target !== "string" || !value.target.length || value.target.length > 4_096 ||
      (value.enabled && !(roleSelector.test(value.target) || managedSelector.test(value.target))) ||
      !("revision" in value) || typeof value.revision !== "string" ||
      !value.revision.length || value.revision.length > 256 || /\s/.test(value.revision)) {
    throw new Error("the private prewalk policy requires enabled, a retained planning target (one exact managed model or @role when enabled), implementation thinking, and a revision");
  }
  return value as Policy;
}

function supportedSession(value: unknown): value is OwnedSession {
  if (!value || typeof value !== "object") return false;
  const session = value as Partial<Session>;
  return !!session.settings && typeof session.settings.getModelRole === "function" &&
    typeof session.modelRegistry?.getAvailable === "function" && Array.isArray(session.scopedModels) &&
    [session.isBusyForSnapshot, session.isSessionTransitioning, session.hasAdmittedSubmission,
      session.isDisposed, session.isAborting, session.isRunActive].every(flag => typeof flag === "boolean") &&
    "wakeSources" in session && typeof session.queuedMessageCount === "number" &&
    typeof session.waitForRunEnd === "function" && typeof session.getAvailableModels === "function" &&
    typeof session.waitForSessionTransition === "function" &&
    typeof session.subscribe === "function" && typeof session.configuredThinkingLevel === "function" &&
    typeof session.setModelTemporary === "function" && typeof session.setThinkingLevel === "function" &&
    typeof session.armPrewalk === "function" && typeof session.disarmPrewalk === "function" &&
    typeof session.getPrewalkState === "function" && typeof session.emitNotice === "function" &&
    typeof session.agent?.addBeforeModelCall === "function" && typeof session.addDisposer === "function" &&
    typeof session.sessionManager?.getSessionId === "function" &&
    typeof session.sessionManager.getBranch === "function" && typeof session.sessionManager.appendCustomEntry === "function";
}

function idle(session: Session): boolean {
  return !session.isBusyForSnapshot && !session.isSessionTransitioning && !session.hasAdmittedSubmission &&
    !session.isDisposed && !session.isAborting && session.queuedMessageCount === 0 &&
    !session.isRunActive && session.wakeSources === undefined;
}

// OMP19 waitForIdle only drains a model loop; a paused run can still resume
// from jobs, children or queued peer/results. Adoption needs the full run end
// and a fresh wake-source check before any temporary selection or native arm.

function resolveTarget(session: Session, policy: Policy, resolver: Resolver): Resolution & { model: Model } {
  const available = new Set(session.modelRegistry.getAvailable().map(model => `${model.provider}/${model.id}`));
  const scope = session.scopedModels.length
    ? new Set(session.scopedModels.map(({ model }) => `${model.provider}/${model.id}`)) : undefined;
  const models = session.getAvailableModels().filter(model => {
    const key = `${model.provider}/${model.id}`;
    return model.provider.startsWith("noli-") && available.has(key) && (!scope || scope.has(key));
  });
  // Exact choices never degrade to the native resolver's fuzzy matching. Role
  // choices retain the SDK's normal effort resolution, but its pool is hard
  // limited to enabled, scoped Gateway models; it cannot discover an upstream.
  const candidates = roleSelector.test(policy.target) ? models
    : models.filter(model => `${model.provider}/${model.id}` === policy.target);
  const resolved = resolver.resolveModelRoleValue(policy.target, candidates, { settings: session.settings });
  const model = resolved.model;
  const pattern = resolver.resolveConfiguredModelPatterns(policy.target, session.settings)[resolved.matchedPatternIndex ?? 0];
  const key = model ? `${model.provider}/${model.id}` : undefined;
  const parsed = pattern ? resolver.parseModelPattern(pattern, candidates) : undefined;
  const exact = key && (pattern === key || (parsed?.thinkingLevel && pattern === `${key}:${parsed.thinkingLevel}`));
  if (!model || resolved.warning || !exact || !model.provider.startsWith("noli-") ||
      !candidates.some(candidate => candidate.provider === model.provider && candidate.id === model.id)) {
    throw new Error("the planning target is unavailable in this session's managed Gateway model scope");
  }
  return { ...resolved, model };
}

function retainedReceipt(session: Session): Receipt | undefined {
  const branch = session.sessionManager.getBranch();
  for (let index = branch.length - 1; index >= 0; --index) {
    const entry = branch[index]!;
    if (entry.type !== "custom" || entry.customType !== receiptType) continue;
    const value = entry.data;
    if (!value || typeof value !== "object" || !("revision" in value) || typeof value.revision !== "string" ||
        !("phase" in value) || (value.phase !== "pending" && value.phase !== "consumed") ||
        !("implementation" in value) || !value.implementation || typeof value.implementation !== "object" ||
        !("provider" in value.implementation) || typeof value.implementation.provider !== "string" ||
        !("id" in value.implementation) || typeof value.implementation.id !== "string" ||
        ("thinkingLevel" in value && value.thinkingLevel !== undefined && typeof value.thinkingLevel !== "string")) {
      throw new Error("the private prewalk lifecycle receipt is invalid");
    }
    return { revision: value.revision, phase: value.phase,
      implementation: { provider: value.implementation.provider, id: value.implementation.id },
      thinkingLevel: "thinkingLevel" in value ? value.thinkingLevel : undefined };
  }
}

export default async function prewalk(pi: API): Promise<void> {
  const root = process.env.NOLI_OMP_SDK_ROOT;
  const directory = process.env.NOLI_BRIDGE_DIR;
  if (!root || !directory) return;
  // These public SDK subpaths bind the managed release, not the loose
  // extension's host installation or a developer checkout.
  const { cfgPrewalkEnabled } = await import(pathToFileURL(join(root, "src/session/settings.ts")).href) as {
    cfgPrewalkEnabled: Setting<boolean>;
  };
  const resolver = await import(pathToFileURL(join(root, "src/config/model-resolver.ts")).href) as Resolver;
  const policyPath = join(directory, "prewalk.json");
  const owned = new Set<OwnedSession>();

  const adopt = async (_event: unknown, context: Context): Promise<void> => {
    const fresh = !_event || typeof _event !== "object" || !("type" in _event) || _event.type !== "session_tree";
    const newSession = !!_event && typeof _event === "object" && "reason" in _event && _event.reason === "new";
    if (context.agent.kind !== "main") return;
    const value = pi.pi.AgentRegistry.global().get(context.agent.id)?.session;
    if (!supportedSession(value)) throw new Error("The managed OMP SDK does not expose Noli's native prewalk controls.");
    const session = value;
    if (session[stateKey]) {
      await session[stateKey]!.adopt(fresh, newSession);
      return;
    }
    owned.add(session);
    let disposed = false;
    let epoch = 0;
    let source: string | undefined;
    let desired: Policy | undefined;
    let lastPolicy: Policy | undefined;
    let applied: Policy | undefined;
    let failureHandled = false;
    let failure: string | undefined;
    let ownedTarget: Selection | undefined;
    let scheduled: NodeJS.Timeout | undefined;
    let applying = false;
    let selecting = false;
    const previousEnabled = cfgPrewalkEnabled.get(session.settings);
    const previousRuntime = cfgPrewalkEnabled.provenance(session.settings) === "runtime";
    const state = { id: session.sessionManager.getSessionId() } as State;
    const current = (capturedEpoch: number): boolean => !disposed && !session.isDisposed && epoch === capturedEpoch &&
      pi.pi.AgentRegistry.global().get(context.agent.id)?.session === session &&
      state.id === session.sessionManager.getSessionId();
    let previousStatus: string | undefined;
    let previousImplementationStatus: string | undefined;
    const status = (): void => {
      const model = session.model;
      const pending = session.getPrewalkState();
      const next = pending && model ? `${model.provider}/${model.id}` : undefined;
      if (next !== previousStatus) {
        previousStatus = next;
        context.ui.setStatus("noli.prewalk-active", next);
      }
      const target = ownedTarget?.model ?? pending?.target;
      const implementation = (pending || selecting) && target ? `${target.provider}/${target.id}` : undefined;
      if (implementation !== previousImplementationStatus) {
        previousImplementationStatus = implementation;
        context.ui.setStatus("noli.prewalk-implementation", implementation);
      }
    };
    const needsApplication = (): boolean => desired
      ? !applied || desired.revision !== applied.revision || desired.thinking !== applied.thinking ||
        (!!failure && !failureHandled) : !failureHandled;
    const reportFailure = (detail: string): void => {
      const message = `Noli could not apply prewalk: ${detail}. No non-Gateway planning model will be selected. Choose an available planning model, disable prewalk or reload the session to retry.`;
      if (failure !== message) {
        failureHandled = false;
        session.emitNotice("error", message, "prewalk");
      }
      failure = message;
    };
    const refresh = (): void => {
      if (disposed) return;
      try {
        let nextSource: string;
        try { nextSource = readFileSync(policyPath, "utf8"); }
        catch { source = undefined; throw new Error("the private prewalk policy could not be read"); }
        if (nextSource === source) return;
        source = nextSource;
        const next = policyFromJSON(nextSource);
        if (lastPolicy && next.revision === lastPolicy.revision &&
            (next.enabled !== lastPolicy.enabled || next.target !== lastPolicy.target)) {
          throw new Error("the private prewalk policy changed without a new revision");
        }
        lastPolicy = next;
        desired = next;
        failure = undefined;
      } catch (error) {
        // Cache invalid bytes too; only an unreadable file needs another read.
        // An unchanged malformed snapshot must not disarm/re-notify every poll.
        desired = undefined;
        const detail = error instanceof Error && (error.message.startsWith("the private prewalk") ||
          error.message.startsWith("the planning target")) ? error.message : "the private policy could not be read or resolved";
        reportFailure(detail);
      }
    };
    const record = (policy: Policy, phase: Receipt["phase"], target: Selection): void => {
      session.sessionManager.appendCustomEntry(receiptType, {
        revision: policy.revision, phase,
        implementation: { provider: target.model.provider, id: target.model.id }, thinkingLevel: target.thinkingLevel,
      } satisfies Receipt);
    };
    const apply = async (capturedEpoch: number): Promise<void> => {
      const next = desired;
      if (next) failure = undefined;
      if (!current(capturedEpoch) || !idle(session)) return;
      const retained = session.getPrewalkState() || selecting ? ownedTarget : undefined;
      let planning: Selection | undefined;
      let implementation = retained;
      try {
        const receipt = retainedReceipt(session);
        if (next?.enabled && !(receipt?.revision === next.revision && receipt.phase === "consumed")) {
          planning = resolveTarget(session, next, resolver);
        }
        if (!implementation && next?.enabled) {
          const model = session.model;
          if (!model?.provider.startsWith("noli-")) throw new Error("the implementation model is unavailable in this session's managed Gateway model scope");
          implementation = { model, thinkingLevel: next.thinking ?? session.configuredThinkingLevel() };
        }
        if (implementation && next?.thinking != null) implementation = { ...implementation, thinkingLevel: next.thinking };
      } catch (error) {
        reportFailure(error instanceof Error ? error.message : "the planning model could not be resolved");
      }
      if (!current(capturedEpoch) || !idle(session)) return;
      session.disarmPrewalk();
      ownedTarget = undefined;
      // Temporary planning never becomes the retained composer selection. Off
      // cancels an uncommitted cycle back to implementation; a consumed cycle
      // keeps its working model. Native automatic arming stays disabled.
      selecting = !!planning || !!retained;
      try {
        if (retained && (!next?.enabled || failure)) {
          await session.setModelTemporary(retained.model, retained.thinkingLevel, { ephemeral: true });
          if (next) record(next, "consumed", retained);
        } else if (next && !next.enabled && applied?.enabled && session.model) {
          record(next, "consumed", { model: session.model, thinkingLevel: session.configuredThinkingLevel() });
        } else if (planning && implementation && !failure) {
          ownedTarget = implementation;
          status();
          if (applied?.revision !== next!.revision || !retained) {
            await session.setModelTemporary(planning.model, planning.thinkingLevel, { ephemeral: true });
          }
          if (!current(capturedEpoch) || !idle(session)) return;
          ownedTarget = implementation;
          if (session.armPrewalk(implementation.model, implementation.thinkingLevel)) record(next!, "pending", implementation);
          else { record(next!, "consumed", implementation); ownedTarget = undefined; }
        } else if (next?.enabled && implementation && !failure && next.thinking !== null &&
            next.thinking !== session.configuredThinkingLevel()) {
          // An effort-only update after handoff changes implementation effort,
          // never restarts planning or re-arms the consumed one-shot.
          session.setThinkingLevel(next.thinking);
        }
        if (!current(capturedEpoch)) return;
        if (next) applied = next;
        failureHandled = true;
        selecting = false;
        status();
        context.ui.setStatus("noli.prewalk-adopting", undefined);
      } catch {
        if (current(capturedEpoch)) {
          selecting = false;
          reportFailure("the native planning model selection could not be applied");
          if (next) applied = next;
          failureHandled = true;
          status();
          context.ui.setStatus("noli.prewalk-adopting", undefined);
        }
      }
    };
    const schedule = (): void => {
      if (disposed || scheduled || applying || !needsApplication()) return;
      // A macrotask is essential: native waitForRunEnd drains awaited extension
      // callbacks too. Returning/awaiting this task from one would deadlock.
      scheduled = setTimeout(() => {
        scheduled = undefined;
        void applyWhenIdle();
      }, 0);
      scheduled.unref();
    };
    const applyWhenIdle = async (): Promise<void> => {
      if (disposed || applying || !needsApplication()) return;
      applying = true;
      const capturedEpoch = epoch;
      try {
        await session.waitForSessionTransition();
        await session.waitForRunEnd();
        if (!current(capturedEpoch)) return;
        refresh();
        if (!needsApplication()) return;
        if (!idle(session)) return;
        // The SDK temporary setter is asynchronous. The primary-call gate
        // stays closed until selection and native arming are both complete.
        if (current(capturedEpoch)) await apply(capturedEpoch);
      } catch {
        if (current(capturedEpoch)) {
          reportFailure("the native idle boundary could not be applied");
          context.ui.setStatus("noli.prewalk-adopting", undefined);
        }
      } finally {
        applying = false;
      }
    };
    state.adopt = async (fresh, newSession = false) => {
      if (disposed) return;
      const id = session.sessionManager.getSessionId();
      if (!fresh && state.id === id) { refresh(); schedule(); return; }
      if (state.id !== id) {
        // The adapter deliberately requests new_session after CLI startup.
        // Native automatic Prewalk is disabled, so carry the retained main
        // through that reset rather than mistaking temporary planning for main.
        if (newSession && ownedTarget) selecting = true;
        else { ownedTarget = undefined; selecting = false; }
      }
      state.id = id;
      const capturedEpoch = ++epoch;
      applied = undefined;
      failureHandled = false;
      refresh();
      context.ui.setStatus("noli.prewalk-adopting", id);
      cfgPrewalkEnabled.override(session.settings, false);
      // Native Setting.listen is microtask-coalesced. Let its automatic
      // disarm run BEFORE arming our explicit target, never afterwards.
      await Promise.resolve();
      if (!current(capturedEpoch)) return;
      // Initial/resumed startup has no admitted work and session_start is
      // awaited before prompt dispatch. Transition callbacks instead defer;
      // they must never await waitForRunEnd or a transition that contains them.
      if (idle(session)) {
        applying = true;
        try { await apply(capturedEpoch); } finally { applying = false; }
      } else schedule();
    };
    const gate = session.agent.addBeforeModelCall(() => {
      status();
      refresh();
      if (!failure && ownedTarget && applied?.enabled) {
        try { resolveTarget(session, applied, resolver); }
        catch { reportFailure("the planning target is unavailable in this session's managed Gateway model scope"); }
      }
      schedule();
      const reason = failure ?? (selecting || !applied || state.id !== session.sessionManager.getSessionId()
        ? "Noli prewalk is waiting for session adoption at a safe native idle boundary. The primary model request was not sent; retry after the pending policy is applied."
        : undefined);
      if (reason) {
        session.emitNotice("error", reason, "prewalk");
        return { stop: true, reason };
      }
    });
    const stopStatus = session.subscribe(event => {
      if (event.type === "notice" && event.source === "prewalk" && event.level === "info" &&
          event.message?.startsWith("Prewalk: switched to ") && ownedTarget && applied && !session.getPrewalkState() &&
          session.model?.provider === ownedTarget.model.provider && session.model.id === ownedTarget.model.id) {
        record(applied, "consumed", ownedTarget);
        ownedTarget = undefined;
        status();
      } else if (event.type === "model_changed") queueMicrotask(() => { if (current(epoch)) status(); });
      else if (event.type === "agent_end") schedule();
    });
    // A small lifetime-bounded poll survives the private file's atomic rename
    // and retries admission/background guards without wrapping native APIs.
    // Unchanged revisions never rearm a consumed one-shot, including after
    // model_changed/agent_end; run end only retries a pending policy adoption.
    const poll = setInterval(() => {
      if (!current(epoch)) return;
      refresh();
      if (needsApplication()) schedule();
      status();
    }, pollMilliseconds);
    poll.unref();
    state.dispose = () => {
      if (disposed) return;
      disposed = true;
      ++epoch;
      clearInterval(poll);
      clearTimeout(scheduled);
      gate();
      stopStatus();
      context.ui.setStatus("noli.prewalk-active", undefined);
      const pending = session.getPrewalkState();
      context.ui.setStatus("noli.prewalk-implementation", undefined);
      context.ui.setStatus("noli.prewalk-adopting", undefined);
      if (ownedTarget?.model && pending?.target.provider === ownedTarget.model.provider &&
          pending.target.id === ownedTarget.model.id && pending.thinkingLevel === ownedTarget.thinkingLevel) {
        session.disarmPrewalk();
      }
      if (cfgPrewalkEnabled.provenance(session.settings) === "runtime" && !cfgPrewalkEnabled.get(session.settings)) {
        if (previousRuntime) cfgPrewalkEnabled.override(session.settings, previousEnabled);
        else cfgPrewalkEnabled.clearOverride(session.settings);
      }
      delete session[stateKey];
      owned.delete(session);
    };
    session[stateKey] = state;
    session.addDisposer(state.dispose);
    await state.adopt(fresh);
  };
  for (const event of ["session_start", "session_switch", "session_branch", "session_tree"]) pi.on(event, adopt);
  pi.on("session_shutdown", (_event, context) => {
    if (context.agent.kind !== "main") return;
    for (const session of owned) session[stateKey]?.dispose();
  });
}
