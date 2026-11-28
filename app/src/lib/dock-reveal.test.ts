import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import type { ForgeApprovalInput, TimelineItem } from "@melonsmasher/noli-contracts";
import { revealInputDock, type DockReveal, type DockTarget } from "./input-dock";

// Runs Composer's actual docked-prompt region on the client runtime, with the
// real input-dock module and presentation queue, against a stand-in store and dock.
async function dockHarness() {
  const source = await readFile(new URL("./components/Composer.svelte", import.meta.url), "utf8");
  const start = source.indexOf("  // --- Docked prompt");
  const end = source.indexOf("  // --- End docked prompt. ---");
  if (start < 0 || end < start) throw new Error("Composer's docked-prompt region moved");
  const inputDock = JSON.stringify(new URL("./input-dock.ts", import.meta.url).href);
  const forge = JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/forge"));
  const code = `
    import { tick } from "svelte";
    import { dockRevealBlocker, dockShows, provideInputDockReveal, revealInputDock } from ${inputDock};
    import { oldestLiveInput, liveInputFor } from ${forge};
    export function mount(seed) {
      let api;
      const dispose = $effect.root(() => {
        let open = $state(seed.open);
        let composerKey = $state(seed.open.machineId + "/" + seed.open.id);
        let items = $state.raw(seed.items);
        let approvals = $state.raw(seed.approvals);
        let editing = $state(null);
        const child = null;
        const subject = () => ({ kind: "thread", thread_id: open.id });
        const store = {
          get open() { return open; },
          get composerKey() { return composerKey; },
          // Timeline items belong to the open thread; approvals are the server-wide canonical journal.
          get liveInput() { return oldestLiveInput(items[open.id] ?? [], approvals, subject()); },
          liveInputFor(requestId) { return liveInputFor(items[open.id] ?? [], approvals, subject(), requestId); },
        };
        const focused = [];
        ${source.slice(start, end)}
        // Stands in for InputDock: it can only focus the prompt it is currently showing.
        dock = { async reveal(target) {
          if (!dockShows(input, target)) return { ok: false, reason: "dock refused" };
          focused.push(input.request_id);
          return { ok: true };
        } };
        api = {
          shown: () => input?.request_id ?? null,
          focused,
          reveal: revealInputDock,
          switchThread(next) { open = next; composerKey = next.machineId + "/" + next.id; },
          edit(value) { editing = value; },
          resolve(requestId) { approvals = approvals.filter(input => input.body.request_id !== requestId); },
        };
      });
      return { api, dispose };
    }
  `;
  const js = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(js, { filename: "dock-reveal.svelte.js", generate: "client", dev: false }).js.code;
  const internal = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const { flush } = await import(internal);
  // This module is compiled from the current Composer source at runtime.
  const module = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
  return { flush, module };
}

const MACHINE = "local", THREAD = "thread-a";
function approval(id: string, created: number, thread = THREAD): ForgeApprovalInput {
  const origin = "https://git.example.test";
  const repository = { provider: "gitlab", project_id: "1" } as const;
  const target = { origin, account: "a", repository, kind: "issue", resource: { type: "gitlab", id: "9", number: id }, web_url: `${origin}/g/r/-/issues/${id}` } as const;
  const owner = { server_id: "s", machine_id: MACHINE, subject: { kind: "thread", thread_id: thread }, controller: null, principal: { kind: "native", binding_id: "b", native_session_id: "n", process_generation: 1 } } as const;
  return {
    subject: { kind: "thread", thread_id: thread }, created_ms: created,
    body: { kind: "input", request_id: `forge-approval:op-${id}`, title: "Approve forge change", state: "live", answer: null, prompt: { kind: "forge_approval", approval: {
      grant_class: null,
      operation: { identity: { operation_id: `op-${id}`, command_id: id, subject: owner.subject, owner: owner.principal, actor: { origin, account: "a", user_id: "1", login: "me", authorization_generation: 1 }, context: { repository: { origin, id: repository }, account: "a", authorization_generation: 1, origin_revision: 1 }, target, payload: { kind: "issue", mutation: { action: "state", closed: true } }, payload_digest: "p", precondition: { kind: "updated_at", value: "2026-10-17T00:00:00Z" } }, state: "prepared", revision: 1, created_ms: created, updated_ms: created },
      approval: { binding: { operation_id: `op-${id}`, digest: `d-${id}`, owner, prepared_revision: 1, tier: "operation", created_ms: created, expires_ms: 9e15 }, state: "pending" },
    } } },
  } as ForgeApprovalInput;
}
const question: TimelineItem = { id: "q", binding_id: "b", entry_id: "e-q", turn_id: "t", on_path: true, created_ms: 1, body: { kind: "input", request_id: "question", title: "Which branch?", state: "live", answer: null, prompt: { kind: "confirm", message: "Use staging?" } } };
const target = (id: string, thread = THREAD): DockTarget => ({ machineId: MACHINE, threadId: thread, requestId: `forge-approval:op-${id}`, operationId: `op-${id}` });

interface Api {
  shown(): string | null; focused: string[]; reveal(target: DockTarget): Promise<DockReveal>;
  switchThread(open: { machineId: string; id: string }): void; edit(value: unknown): void; resolve(requestId: string): void;
}
async function mounted(approvals = [approval("1", 10), approval("2", 20)], items: Record<string, TimelineItem[]> = { [THREAD]: [question] }) {
  const { flush, module } = await dockHarness();
  const { api, dispose } = module.mount({ open: { machineId: MACHINE, id: THREAD, view: null }, items, approvals }) as { api: Api; dispose: () => void };
  flush();
  return { api, dispose, flush };
}

test("an awaiting row shows exactly its operation, ahead of an older question and an older approval", async () => {
  const { api, dispose, flush } = await mounted();
  try {
    expect(api.shown()).toBe("question");
    expect(await api.reveal(target("2"))).toEqual({ ok: true });
    expect(api.shown()).toBe("forge-approval:op-2");
    expect(api.focused).toEqual(["forge-approval:op-2"]);
    expect(await api.reveal(target("1"))).toEqual({ ok: true });
    expect(api.shown()).toBe("forge-approval:op-1");
    expect(api.focused).toEqual(["forge-approval:op-2", "forge-approval:op-1"]);
    // Once the pinned approval is answered, the dock returns to the oldest prompt.
    api.resolve("forge-approval:op-1"); flush();
    expect(api.shown()).toBe("question");
    // A pin lasts for one visit: leaving and returning shows the oldest prompt again.
    expect(await api.reveal(target("2"))).toEqual({ ok: true });
    api.switchThread({ machineId: MACHINE, id: "thread-b" }); flush();
    api.switchThread({ machineId: MACHINE, id: THREAD }); flush();
    expect(api.shown()).toBe("question");
  } finally { dispose(); }
});

test("a mismatched operation ID never focuses another operation's prompt", async () => {
  const { api, dispose } = await mounted();
  try {
    const forged = { ...target("2"), operationId: "op-1" };
    expect(await api.reveal(forged)).toEqual({ ok: false, reason: "This approval is no longer waiting in the message dock." });
    expect(api.shown()).toBe("question");
    expect(api.focused).toEqual([]);
    expect((await api.reveal(target("9"))).ok).toBe(false);
    expect(api.focused).toEqual([]);
  } finally { dispose(); }
});

test("switching threads during the reveal focuses nothing and leaves the new thread's dock alone", async () => {
  const { api, dispose, flush } = await mounted([approval("1", 10), approval("2", 20), approval("3", 5, "thread-b")]);
  try {
    const pending = api.reveal(target("2"));
    api.switchThread({ machineId: MACHINE, id: "thread-b" }); flush();
    expect(await pending).toEqual({ ok: false, reason: "The thread changed before its approval could be shown." });
    expect(api.focused).toEqual([]);
    expect(api.shown()).toBe("forge-approval:op-3");
    // Going back does not resurrect the abandoned pin.
    api.switchThread({ machineId: MACHINE, id: THREAD }); flush();
    expect(api.shown()).toBe("question");
  } finally { dispose(); }
});

test("when the dock cannot show the approval it says why instead of doing nothing", async () => {
  const { api, dispose, flush } = await mounted();
  try {
    expect(await api.reveal(target("2", "thread-b"))).toEqual({ ok: false, reason: "Open this thread to review the approval in its message dock." });
    api.edit({ id: "queued" }); flush();
    expect(await api.reveal(target("2"))).toEqual({ ok: false, reason: "Finish or cancel editing the queued message to review this approval." });
    expect(api.shown()).toBeNull();
    expect(api.focused).toEqual([]);
  } finally { dispose(); }
});

test("no mounted dock still answers the row", async () => {
  expect(await revealInputDock(target("1"))).toEqual({ ok: false, reason: "Open this thread to review the approval in its message dock." });
});


test("exact CI content consent is queued in the message dock and survives thread switches", async () => {
  const base = approval("1", 10).body;
  if (base.kind !== "input" || base.prompt.kind !== "forge_approval") throw new Error("fixture approval missing");
  const handle = base.prompt.approval.operation.identity.target;
  const consent: TimelineItem = { ...question, id:"ci-consent", created_ms:0, body: {
    kind:"input", request_id:"forge-read:ci-content", title:"Permit native CI content read", state:"live", answer:null,
    prompt: { kind:"forge_read_consent", selection: {
      run:{ ...handle,kind:"pipeline",resource:{type:"gitlab",id:"501",number:null} },
      job:{ ...handle,kind:"job",resource:{type:"gitlab",id:"803",number:null} },
      sha:"1".repeat(40),attempt:null,
    },class:{type:"log"} },
  } };
  const { api, dispose, flush } = await mounted([], { [THREAD]: [consent, question] });
  try {
    expect(api.shown()).toBe("forge-read:ci-content");
    api.switchThread({ machineId:MACHINE,id:"thread-b" }); flush();
    expect(api.shown()).toBe(null);
    api.switchThread({ machineId:MACHINE,id:THREAD }); flush();
    expect(api.shown()).toBe("forge-read:ci-content");
    expect(consent.body.kind === "input" && consent.body.prompt.kind === "forge_read_consent" && consent.body.prompt.selection.sha).toBe("1".repeat(40));
  } finally { dispose(); }
});
