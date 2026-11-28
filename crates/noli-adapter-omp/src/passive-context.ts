// Own explicitly passive hidden text before OMP counts it as queued work.
// Unknown, visible, user-attributed and turn-triggering paths remain native.
type Payload = {
  customType: string;
  content: string | { type: "text"; text: string }[];
  display?: boolean;
  details?: unknown;
  attribution?: "user" | "agent";
};
type Options = { deliverAs?: string; triggerTurn?: boolean };
type Event = { type: string; message?: {
  role?: string; toolName?: string; isError?: boolean; customType?: string; details?: unknown;
} };
type Session = {
  isStreaming: boolean;
  sendCustomMessage(message: unknown, options?: Options): Promise<boolean>;
  subscribe(listener: (event: Event) => void): unknown;
  sessionManager: { getSessionId(): string };
};
type Context = { agent: { id: string } };
type ContextMessage = { role: string; customType?: string; content?: unknown; details?: unknown };
type API = {
  pi?: { AgentRegistry?: { global(): { get(id: string): { session?: unknown } | undefined } } };
  on(event: "session_start" | "session_switch" | "session_branch", handler: (event: unknown, ctx: Context) => void): void;
  on(event: "before_agent_start", handler: (event: unknown, ctx: Context) => { message: Payload } | undefined): void;
  on(event: "context", handler: (event: { messages: ContextMessage[] }) => { messages: ContextMessage[] }): void;
};
type State = { id: string; epoch: string; pending: { sequence: number; payload: Payload }[]; sequence: number };
// Per-session state survives extension factory reloads without stacking wrappers.
const stateKey = Symbol.for("codes.noli.passive-context.v1");
type OwnedSession = Session & { [stateKey]?: State };
const envelopeType = "noli-passive-context";
function passivePayload(value: unknown): value is Payload {
  if (!value || typeof value !== "object" || !("customType" in value) ||
      typeof value.customType !== "string" || !("content" in value)) return false;
  if ("attribution" in value && value.attribution !== undefined && value.attribution !== "agent") return false;
  if ("display" in value && value.display !== undefined && value.display !== false) return false;
  return typeof value.content === "string" || (Array.isArray(value.content) &&
    value.content.every(part => part && typeof part === "object" &&
      part.type === "text" && typeof part.text === "string"));
}
function supportedSession(value: unknown): value is OwnedSession {
  if (!value || typeof value !== "object") return false;
  return "isStreaming" in value && typeof value.isStreaming === "boolean" &&
    "sendCustomMessage" in value && typeof value.sendCustomMessage === "function" &&
    "subscribe" in value && typeof value.subscribe === "function" &&
    "sessionManager" in value && !!value.sessionManager && typeof value.sessionManager === "object" &&
    "getSessionId" in value.sessionManager && typeof value.sessionManager.getSessionId === "function";
}

export default function passiveContext(pi: API): void {
  const adopt = (_event: unknown, ctx: Context): void => {
    const session = pi.pi?.AgentRegistry?.global().get(ctx.agent.id)?.session;
    if (!supportedSession(session)) return;
    const id = session.sessionManager.getSessionId();
    const previous = session[stateKey];
    if (previous) {
      if (previous.id !== id) { previous.id = id; previous.pending = []; }
      return;
    }
    const state: State = { id, epoch: crypto.randomUUID(), pending: [], sequence: 0 };
    session[stateKey] = state;
    const original = session.sendCustomMessage;
    session.sendCustomMessage = function(message, options) {
      if (options?.deliverAs !== "nextTurn" ||
          (options.triggerTurn !== undefined && options.triggerTurn !== false) ||
          !this.isStreaming || !passivePayload(message)) return original.call(this, message, options);
      // Rekey synchronously even if a future runtime changes lifecycle timing.
      const id = this.sessionManager.getSessionId();
      if (state.id !== id) { state.id = id; state.pending = []; }
      let snapshot: Payload;
      try { snapshot = structuredClone(message); }
      catch { return original.call(this, message, options); }
      snapshot.attribution = "agent";
      state.pending.push({ sequence: ++state.sequence, payload: snapshot });
      return Promise.resolve(false);
    };
    session.subscribe(event => {
      if (event.type !== "message_end") return;
      const message = event.message;
      if (message?.role === "toolResult" && message.toolName === "todo" && !message.isError) {
        state.pending = state.pending.filter(entry => entry.payload.customType !== "todo-error-reminder");
      }
      // Consume only after native message publication. Cancelled/retried policy
      // preparation leaves context intact; arrivals after its snapshot stay pending.
      const details = message?.details;
      if (message?.role === "custom" && message.customType === envelopeType &&
          details && typeof details === "object" && "session" in details && details.session === state.id &&
          "epoch" in details && details.epoch === state.epoch &&
          "through" in details && typeof details.through === "number") {
        const through = details.through;
        state.pending = state.pending.filter(entry => entry.sequence > through);
      }
    });
  };
  pi.on("session_start", adopt);
  pi.on("session_switch", adopt);
  pi.on("session_branch", adopt);
  // Return preparation context, rather than appending directly to Agent state:
  // a running loop's dequeued user batch has its own provider-context snapshot.
  pi.on("before_agent_start", (_event, ctx) => {
    const session = pi.pi?.AgentRegistry?.global().get(ctx.agent.id)?.session;
    if (!supportedSession(session)) return;
    const state = session[stateKey];
    if (!state || state.id !== session.sessionManager.getSessionId() || !state.pending.length) return;
    const messages = state.pending.map(entry => entry.payload);
    const content = messages.flatMap(message => typeof message.content === "string"
      ? [{ type: "text" as const, text: message.content }] : message.content);
    return { message: { customType: envelopeType, content, display: false, attribution: "agent",
      details: { session: state.id, epoch: state.epoch, through: state.pending[state.pending.length - 1].sequence,
        entries: state.pending.map(entry => ({ ...entry })), messages } } };
  });
  // Native steering and follow-up batches may both prepare before publication.
  // Filter by session/sequence on every provider context, including history replay.
  pi.on("context", event => {
    const seen = new Map<string, Set<number>>();
    const messages: ContextMessage[] = [];
    for (const message of event.messages) {
      const details = message.details;
      if (message.role !== "custom" || message.customType !== envelopeType ||
          !details || typeof details !== "object" || !("session" in details) ||
          typeof details.session !== "string" || !("epoch" in details) || typeof details.epoch !== "string" ||
          !("entries" in details) || !Array.isArray(details.entries)) {
        messages.push(message); continue;
      }
      if (!details.entries.every(entry => entry && typeof entry === "object" &&
          typeof entry.sequence === "number" && passivePayload(entry.payload))) {
        messages.push(message); continue;
      }
      const key = JSON.stringify([details.session, details.epoch]);
      let sequences = seen.get(key);
      if (!sequences) { sequences = new Set(); seen.set(key, sequences); }
      const payloads: Payload[] = [];
      for (const entry of details.entries) {
        if (sequences.has(entry.sequence)) continue;
        sequences.add(entry.sequence); payloads.push(entry.payload);
      }
      if (payloads.length) messages.push({ ...message, content: payloads.flatMap(payload =>
        typeof payload.content === "string" ? [{ type: "text", text: payload.content }] : payload.content) });
    }
    return { messages };
  });
}
