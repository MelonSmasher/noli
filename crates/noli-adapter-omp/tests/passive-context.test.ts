import { expect, test } from "bun:test";
import passiveContext from "../src/passive-context";
type Message = { role?: string; toolName?: string; isError?: boolean; customType?: string; details?: unknown };
type HookResult = { message: { customType: string; content: unknown; details?: unknown } } | undefined;
type ContextMessage = { role: string; customType?: string; content?: unknown; details?: unknown };
function fixture() {
  let id = "first";
  let lifecycle: ((event: unknown, ctx: { agent: { id: string } }) => void) | undefined;
  let prepare: ((event: unknown, ctx: { agent: { id: string } }) => HookResult) | undefined;
  let result: ((event: { type: string; message?: Message }) => void) | undefined;
  let context: ((event: { messages: ContextMessage[] }) => { messages: ContextMessage[] }) | undefined;
  const native: unknown[][] = [];
  const session = {
    isStreaming: true, sessionManager: { getSessionId: () => id },
    sendCustomMessage: async (message: unknown, options?: { deliverAs?: string; triggerTurn?: boolean }) => {
      native.push([message, options]); return true;
    },
    subscribe: (listener: NonNullable<typeof result>) => { result = listener; },
  };
  const api = {
    pi: { AgentRegistry: { global: () => ({ get: () => ({ session }) }) } },
    on: (event: string, handler: (event: unknown, ctx: { agent: { id: string } }) => HookResult | void) => {
      if (event === "before_agent_start") {
        // Overloads distinguish preparation return values from lifecycle hooks.
        prepare = handler as NonNullable<typeof prepare>;
      } else if (event === "context") context = handler as unknown as NonNullable<typeof context>;
      else lifecycle = handler;
    },
  };
  const ctx = { agent: { id: "root" } };
  passiveContext(api); lifecycle?.({}, ctx);
  return { session, native,
    prepare: () => prepare?.({}, ctx),
    context: (messages: ContextMessage[]) => context!({ messages }).messages,
    publish: (envelope: NonNullable<HookResult>) => result?.({ type: "message_end", message: { role: "custom", ...envelope.message } }),
    success: () => result?.({ type: "message_end", message: { role: "toolResult", toolName: "todo", isError: false } }),
    switchSession: () => { id = "second"; lifecycle?.({}, ctx); },
    reload: () => { passiveContext(api); lifecycle?.({}, ctx); },
  };
}
test("passive context snapshots payload and survives cancelled preparation and reload", async () => {
  const f = fixture();
  const payload = { customType: "context", content: "original", display: false };
  expect(await f.session.sendCustomMessage(payload, { deliverAs: "nextTurn" })).toBe(false);
  payload.content = "mutated";
  expect(f.native).toEqual([]);
  const cancelled = f.prepare();
  expect(cancelled?.message.content).toEqual([{ type: "text", text: "original" }]);
  f.reload();
  const committed = f.prepare();
  expect(committed).toEqual(cancelled);
  f.publish(committed!);
  expect(f.prepare()).toBeUndefined();
});
test("native publication consumes only snapshot while later arrivals remain", async () => {
  const f = fixture();
  await f.session.sendCustomMessage({ customType: "first", content: "one" }, { deliverAs: "nextTurn" });
  const committed = f.prepare()!;
  await f.session.sendCustomMessage({ customType: "second", content: "two" }, { deliverAs: "nextTurn" });
  f.publish(committed);
  expect(f.prepare()?.message.content).toEqual([{ type: "text", text: "two" }]);
});
test("successful todo removes only obsolete reminders", async () => {
  const f = fixture();
  await f.session.sendCustomMessage({ customType: "todo-error-reminder", content: "obsolete" }, { deliverAs: "nextTurn" });
  await f.session.sendCustomMessage({ customType: "other", content: "keep" }, { deliverAs: "nextTurn" });
  f.success();
  expect(f.prepare()?.message.content).toEqual([{ type: "text", text: "keep" }]);
});
test("switch discards outgoing context and admits replacement session context", async () => {
  const f = fixture();
  await f.session.sendCustomMessage({ customType: "context", content: "old" }, { deliverAs: "nextTurn" });
  f.switchSession(); expect(f.prepare()).toBeUndefined();
  await f.session.sendCustomMessage({ customType: "context", content: "new" }, { deliverAs: "nextTurn" });
  expect(f.prepare()?.message.content).toEqual([{ type: "text", text: "new" }]);
});
test("triggered, visible, user-attributed, idle and image paths remain native", async () => {
  const f = fixture();
  const payload = { customType: "context", content: "work" };
  const calls: [unknown, { deliverAs?: string; triggerTurn?: boolean }][] = [
    [payload, { deliverAs: "nextTurn", triggerTurn: true }],
    [payload, { deliverAs: "followUp" }],
    [{ ...payload, display: true }, { deliverAs: "nextTurn" }],
    [{ ...payload, attribution: "user" }, { deliverAs: "nextTurn" }],
    [{ customType: "image", content: [{ type: "image", data: "image" }] }, { deliverAs: "nextTurn" }],
  ];
  for (const [message, options] of calls) await f.session.sendCustomMessage(message, options);
  f.session.isStreaming = false;
  await f.session.sendCustomMessage(payload, { deliverAs: "nextTurn" });
  expect(f.native).toEqual([...calls, [payload, { deliverAs: "nextTurn" }]]);
  expect(f.prepare()).toBeUndefined();
});
test("multiple prepared user batches deliver each passive entry only once including replay", async () => {
  const f = fixture();
  await f.session.sendCustomMessage({ customType: "context", content: "one" }, { deliverAs: "nextTurn" });
  const first = f.prepare()!;
  await f.session.sendCustomMessage({ customType: "context", content: "two" }, { deliverAs: "nextTurn" });
  const second = f.prepare()!;
  const messages = [{ role: "user", content: "USER" }, { role: "custom", ...first.message }, { role: "custom", ...second.message }];
  const expected = [{ type: "text", text: "one" }, { type: "text", text: "two" }];
  expect(f.context(messages).filter(message => message.role === "custom").flatMap(message => message.content)).toEqual(expected);
  f.publish(first); f.publish(second);
  expect(f.context(messages).filter(message => message.role === "custom").flatMap(message => message.content)).toEqual(expected);
  expect(f.prepare()).toBeUndefined();
});
test("resumed history cannot shadow new process passive entries", async () => {
  const old = fixture();
  await old.session.sendCustomMessage({ customType: "context", content: "old" }, { deliverAs: "nextTurn" });
  const history = { role: "custom", ...old.prepare()!.message };
  const resumed = fixture();
  await resumed.session.sendCustomMessage({ customType: "context", content: "new" }, { deliverAs: "nextTurn" });
  const current = { role: "custom", ...resumed.prepare()!.message };
  expect(resumed.context([history, current]).flatMap(message => message.content)).toEqual([
    { type: "text", text: "old" }, { type: "text", text: "new" },
  ]);
});
