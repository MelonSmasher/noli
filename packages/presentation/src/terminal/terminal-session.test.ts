/// <reference types="bun" />
import { afterEach, beforeEach, expect, test, vi } from "bun:test";
import { TerminalSession, type TerminalCall, type TerminalHooks, type TerminalHost, type TerminalSessionState } from "./terminal-session";
import type { StreamEvent, StreamRequest, TerminalDiscipline, TerminalItem, UiCommand, UiError } from "@melonsmasher/noli-contracts";

type TerminalStreams = Pick<TerminalHost, "open" | "close">;
/** What a desktop or mobile transport rejects with: an `Error` carrying the contract fields. */
const uiError = (payload: UiError) => Object.assign(new Error(payload.message), { name: "UiError", class: payload.class, code: payload.code });
/** Real (fake-timer-controlled) globals, wrapped as hosts must. */
const host = (call: TerminalCall, streams: TerminalStreams): TerminalHost => ({
  call, ...streams,
  setTimeout: (run, ms) => setTimeout(run, ms),
  clearTimeout: handle => clearTimeout(handle as number),
  now: () => performance.now(),
});

beforeEach(() => vi.useFakeTimers());
afterEach(() => { vi.clearAllTimers(); vi.useRealTimers(); });
type Deferred<T> = { promise: Promise<T>; resolve: (value: T) => void; reject: (error: unknown) => void };
const deferred = <T>(): Deferred<T> => {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
};
const offline = () => uiError({ class: "unavailable", code: "terminal.input_uncertain", message: "Disconnected", correlation_id: "", retry: { kind: "never" } });
async function until(condition: () => boolean) {
  for (let step = 0; step < 200; step++) {
    if (condition()) return;
    vi.advanceTimersByTime(20);
    await Promise.resolve();
    await Promise.resolve();
  }
  throw new Error("Terminal scenario did not reach the expected state");
}

/** A server without `terminal.stream`: the client ends the stream locally. */
const unsupported: TerminalStreams = {
  open: async (_machine, _request, handler) => {
    handler({ kind: "ended", end: { reason: "failed", error: { class: "unavailable", code: "terminal.stream_unsupported", message: "Compatibility mode", correlation_id: "", retry: { kind: "never" } } } });
    return 1;
  },
  close: () => {},
};

function harness(handle: (command: UiCommand) => Promise<unknown>) {
  let state: TerminalSessionState = { error: "", warning: "", reconnecting: false, exited: false };
  const outputs: string[] = [];
  const calls: UiCommand[] = [];
  const call = (async (_machine: string, command: UiCommand) => {
    calls.push(command);
    if (command.command === "terminal.open") return { command: command.command, result: { terminal_id: "same-pty" } };
    if (command.command === "terminal.close" || command.command === "terminal.resize") return { command: command.command };
    return { command: command.command, result: await handle(command) };
  }) as TerminalCall;
  const session = new TerminalSession("remote", "thread", 80, 24, async data => { outputs.push(data); }, next => { state = next; }, host(call, unsupported));
  return { session, calls, outputs, state: () => state };
}

test("lost write acknowledgement resumes same PTY without sending accepted input twice", async () => {
  let accepted = 0;
  let reads = 0;
  const h = harness(async command => {
    if (command.command === "terminal.write") { accepted = command.sequence; throw offline(); }
    if (command.command === "terminal.read") {
      reads++;
      if (reads === 2) throw offline();
      return { data: reads === 1 ? "prompt" : "recovered", offset: reads === 1 ? 6 : 15, input_sequence: accepted, exited: false };
    }
    throw Error("Unexpected command");
  });
  try {
    await h.session.start();
    h.session.input(new TextEncoder().encode("€"));
    await until(() => h.state().reconnecting);
    await until(() => !h.state().reconnecting);
    expect(h.calls.filter(c => c.command === "terminal.open")).toHaveLength(1);
    expect(h.calls.filter(c => c.command === "terminal.write")).toEqual([{ command: "terminal.write", terminal_id: "same-pty", sequence: 1, data: [226, 130, 172] }]);
    expect(h.outputs).toContain("recovered");
    expect(h.state().error).toBe("");
  } finally { h.session.dispose(); }
});

test("only contract transport/unavailable failures reconnect; other rejections and revoked sessions are permanent", async () => {
  const failures: [unknown, boolean][] = [
    [offline(), true],
    [uiError({ class: "transport", code: "network", message: "Dropped", correlation_id: "", retry: { kind: "never" } }), true],
    [uiError({ class: "transport", code: "session_revoked", message: "Revoked", correlation_id: "", retry: { kind: "never" } }), false],
    [uiError({ class: "input", code: "terminal.missing", message: "Missing", correlation_id: "", retry: { kind: "never" } }), false],
    // Same fields, but not an Error: the host broke the contract.
    [{ class: "unavailable", code: "terminal.input_uncertain", message: "Disconnected" }, false],
    [new Error("Disconnected"), false],
  ];
  for (const [failure, recoverable] of failures) {
    const h = harness(async command => {
      if (command.command === "terminal.write") throw failure;
      if (command.command === "terminal.read") return { data: "", offset: 0, input_sequence: 0, exited: false };
      throw Error("Unexpected command");
    });
    try {
      await h.session.start();
      h.session.input(new Uint8Array([1]));
      await until(() => h.state().reconnecting || h.state().error !== "");
      expect(h.state().reconnecting).toBe(recoverable);
      expect(h.state().error !== "").toBe(!recoverable);
    } finally { h.session.dispose(); }
  }
});

test("interrupt bypasses pending write, fences paste and coalesces rapid Ctrl+C", async () => {
  const write = deferred<unknown>();
  const interrupt = deferred<unknown>();
  let accepted = 0;
  const h = harness(async command => {
    if (command.command === "terminal.read") return { data: "", offset: 0, input_sequence: accepted, exited: false };
    if (command.command === "terminal.write") return write.promise;
    if (command.command === "terminal.interrupt") return interrupt.promise;
    throw Error("Unexpected command");
  });
  try {
    await h.session.start();
    h.session.input(new Uint8Array(12000).fill(97));
    await until(() => h.calls.some(c => c.command === "terminal.write"));
    void h.session.interrupt(); void h.session.interrupt();
    await until(() => h.calls.filter(c => c.command === "terminal.interrupt").length === 2);
    expect(h.calls.filter(c => c.command === "terminal.interrupt").map(c => c.sequence)).toEqual([2, 2]);
    accepted = 2; interrupt.resolve({ sequence: 2 });
    write.resolve({ sequence: 1 });
    vi.advanceTimersByTime(80);
    await Promise.resolve();
    await Promise.resolve();
    expect(h.calls.filter(c => c.command === "terminal.write")).toHaveLength(1);
    h.session.input(new Uint8Array([255, 128, 3]));
    await until(() => h.calls.filter(c => c.command === "terminal.write").length === 2);
    const next = h.calls.filter(c => c.command === "terminal.write")[1]!;
    expect(next.sequence).toBe(3);
    expect(next.data).toEqual([255, 128, 3]);
  } finally { h.session.dispose(); }
});

test("rejected backpressure retries the same frame and oversized paste remains cancelable", async () => {
  let attempts = 0;
  let accepted = 0;
  const h = harness(async command => {
    if (command.command === "terminal.read") return { data: "", offset: 0, input_sequence: accepted, exited: false };
    if (command.command === "terminal.write") {
      attempts++;
      if (attempts === 1) throw uiError({ class: "conflict", code: "terminal.backpressure", message: "Full", correlation_id: "", retry: { kind: "never" } });
      accepted = command.sequence; return { sequence: accepted };
    }
    if (command.command === "terminal.interrupt") { accepted = command.sequence; return { sequence: accepted }; }
    throw Error("Unexpected command");
  });
  try {
    await h.session.start(); h.session.input(new Uint8Array([1, 2]));
    await until(() => attempts === 2);
    expect(h.calls.filter(c => c.command === "terminal.write").map(c => ({ sequence: c.sequence, data: c.data }))).toEqual([{ sequence: 1, data: [1, 2] }, { sequence: 1, data: [1, 2] }]);
    h.session.input(new Uint8Array(256 * 1024 + 1));
    expect(h.state().warning).toContain("not sent");
    expect(h.state().error).toBe("");
    await h.session.interrupt();
    expect(h.state().warning).toBe("");
  } finally { h.session.dispose(); }
});

test("shell exit discards pending paste and active input counts against the queue bound", async () => {
  const write = deferred<unknown>();
  let exited = false;
  const h = harness(async command => {
    if (command.command === "terminal.read") return { data: "", offset: 0, input_sequence: 0, exited };
    if (command.command === "terminal.write") return write.promise;
    throw Error("Unexpected command");
  });
  try {
    await h.session.start();
    h.session.input(new Uint8Array(4096));
    h.session.input(new Uint8Array(256 * 1024 - 4096));
    h.session.input(new Uint8Array([1]));
    expect(h.state().warning).toContain("not sent");
    exited = true;
    await until(() => h.state().exited);
    write.resolve({ sequence: 1 });
    await Promise.resolve(); await Promise.resolve();
    expect(h.calls.filter(c => c.command === "terminal.write")).toHaveLength(1);
    expect(h.state().error).toBe("");
  } finally { h.session.dispose(); }
});

test("dimensions changed while opening are applied once the PTY exists", async () => {
  const opened = deferred<unknown>();
  const sizes: { cols: number; rows: number }[] = [];
  const call = (async (_machine: string, command: UiCommand) => {
    if (command.command === "terminal.open") return opened.promise;
    if (command.command === "terminal.resize") { sizes.push({ cols: command.cols, rows: command.rows }); return { command: command.command }; }
    if (command.command === "terminal.read") return { command: command.command, result: { data: "", offset: 0, input_sequence: 0, exited: false } };
    return { command: command.command };
  }) as TerminalCall;
  const session = new TerminalSession("remote", "thread", 80, 24, async () => {}, () => {}, host(call, unsupported));
  try {
    const starting = session.start();
    session.resize(103, 37);
    vi.advanceTimersByTime(100);
    expect(sizes).toEqual([]);
    opened.resolve({ command: "terminal.open", result: { terminal_id: "delayed" } });
    await starting;
    expect(sizes).toEqual([{ cols: 103, rows: 37 }]);
  } finally { session.dispose(); }
});

test("terminal.open asks for shell integration as configured and keeps the shell's mark", async () => {
  for (const [integration, mark] of [[true, "secret"], [false, undefined]] as const) {
    const opens: UiCommand[] = [];
    const call = (async (_machine: string, command: UiCommand) => {
      opens.push(command);
      if (command.command === "terminal.open") return { command: command.command, result: { terminal_id: "pty", shell_mark: mark } };
      return { command: command.command };
    }) as TerminalCall;
    const streams: TerminalStreams = { open: async () => 1, close: () => {} };
    const session = new TerminalSession("remote", "thread", 80, 24, async () => {}, () => {}, host(call, streams), {}, integration);
    try {
      expect(session.shellMark).toBeNull();
      await session.start();
      expect(opens[0]).toMatchObject({ command: "terminal.open", shell_integration: integration });
      expect(session.shellMark).toBe(mark ?? null);
    } finally { session.dispose(); }
  }
});

test("the stream opens right after terminal.open, never behind a resize reply", async () => {
  const opened = deferred<unknown>();
  const resizes: Deferred<unknown>[] = [];
  const call = (async (_machine: string, command: UiCommand) => {
    if (command.command === "terminal.open") return opened.promise;
    if (command.command === "terminal.resize") { const reply = deferred<unknown>(); resizes.push(reply); return reply.promise; }
    return { command: command.command };
  }) as TerminalCall;
  const opens: StreamRequest[] = [];
  const streams: TerminalStreams = { open: async (_machine, request) => { opens.push(request); return 1; }, close: () => {} };
  const session = new TerminalSession("remote", "thread", 80, 24, async () => {}, () => {}, host(call, streams));
  try {
    const starting = session.start();
    session.resize(103, 37);
    vi.advanceTimersByTime(100);
    opened.resolve({ command: "terminal.open", result: { terminal_id: "pty" } });
    await starting;
    expect(resizes).toHaveLength(1);
    expect(opens).toEqual([{ stream: "terminal", terminal_id: "pty", after: null }]);
  } finally { session.dispose(); }
});

// Stream mode: a server with `terminal.stream`.

const terminal = (...items: TerminalItem[]): StreamEvent => ({ kind: "items", items: items.map(item => ({ stream: "terminal", item })) });
const ECHOING: TerminalDiscipline = { canonical: true, echo: true, echo_erase: true, erase: 0x7f };
const inputState = (accepted: number, settled = accepted, muted = 0): TerminalItem => ({
  type: "input", accepted, delivered: accepted, settled, muted, discipline: ECHOING,
});
const output = (offset: number, data: string, echo_fence = 0, discipline = ECHOING): TerminalItem => ({ type: "output", offset, data, echo_fence, discipline });
const failedEnd = (errorClass: "unavailable" | "input", code: string): StreamEvent => ({
  kind: "ended", end: { reason: "failed", error: { class: errorClass, code, message: code, correlation_id: "", retry: { kind: "never" } } },
});
const backpressure = () => uiError({ class: "conflict", code: "terminal.backpressure", message: "Full", correlation_id: "", retry: { kind: "never" } });
const flush = async () => { for (let step = 0; step < 20; step++) await Promise.resolve(); };

function streamHarness(hooks: TerminalHooks = {}) {
  let state: TerminalSessionState = { error: "", warning: "", reconnecting: false, exited: false };
  const outputs: string[] = [];
  const calls: UiCommand[] = [];
  const writes: { sequence: number; data: number[]; reply: Deferred<unknown> }[] = [];
  const interrupts: { sequence: number; reply: Deferred<unknown> }[] = [];
  const opens: { id: number; after: number | null | undefined; handler: (event: StreamEvent) => void }[] = [];
  const closes: number[] = [];
  let render: Promise<void> | null = null;
  const call = (async (_machine: string, command: UiCommand) => {
    calls.push(command);
    if (command.command === "terminal.open") return { command: command.command, result: { terminal_id: "pty" } };
    if (command.command === "terminal.close" || command.command === "terminal.resize") return { command: command.command };
    if (command.command === "terminal.write") {
      const reply = Promise.withResolvers<unknown>();
      writes.push({ sequence: command.sequence, data: command.data, reply });
      return { command: command.command, result: await reply.promise };
    }
    if (command.command === "terminal.interrupt") {
      const reply = Promise.withResolvers<unknown>();
      interrupts.push({ sequence: command.sequence, reply });
      return { command: command.command, result: await reply.promise };
    }
    throw Error(`Unexpected command ${command.command}`);
  }) as TerminalCall;
  const streams: TerminalStreams = {
    open: async (_machine, request, handler) => {
      const id = opens.length + 1;
      opens.push({ id, after: request.stream === "terminal" ? request.after : undefined, handler });
      return id;
    },
    close: (_machine, id) => { closes.push(id); },
  };
  const session = new TerminalSession("remote", "thread", 80, 24, async data => { outputs.push(data); if (render) await render; }, next => { state = next; }, host(call, streams), hooks);
  const emit = async (event: StreamEvent) => { opens.at(-1)!.handler(event); await flush(); };
  const block = () => { const gate = Promise.withResolvers<void>(); render = gate.promise; return () => { render = null; gate.resolve(); }; };
  /** Starts and attaches: the first `input` item reports the PTY's admitted sequence. */
  const attach = async (accepted = 0) => { await session.start(); await emit(terminal(inputState(accepted))); };
  const sequences = () => writes.map(w => w.sequence);
  return { session, calls, outputs, writes, interrupts, opens, closes, emit, block, attach, sequences, state: () => state };
}
const key = (text: string) => new TextEncoder().encode(text);

test("output is pushed and rendered without any terminal.read or timer", async () => {
  const h = streamHarness();
  try {
    await h.session.start();
    expect(h.opens).toHaveLength(1);
    expect(h.opens[0]!.after).toBeNull();
    await h.emit(terminal({ type: "reset", reason: "initial", offset: 2, data: "$ " }));
    await h.emit(terminal(output(7, "ls\r\na"), output(9, "b\n")));
    expect(h.outputs).toEqual(["$ ", "ls\r\na", "b\n"]);
    vi.advanceTimersByTime(5000);
    await flush();
    // The PTY was opened at the session's size: no resize round trip.
    expect(h.calls.map(c => c.command)).toEqual(["terminal.open"]);
    expect(h.opens).toHaveLength(1);
  } finally { h.session.dispose(); }
});

test("rapid keystrokes pipeline up to the window with consecutive sequences before any reply", async () => {
  const h = streamHarness();
  try {
    await h.attach(5);
    for (const ch of "abcdefghij") h.session.input(key(ch), ch);
    await flush();
    expect(h.sequences()).toEqual([6, 7, 8, 9, 10, 11, 12, 13]);
    expect(h.writes.map(w => String.fromCharCode(...w.data)).join("")).toBe("abcdefgh");
  } finally { h.session.dispose(); }
});

test("keystrokes queued while the window is full coalesce into one frame", async () => {
  const fences: number[] = [];
  const h = streamHarness({ outputFence: bytes => fences.push(bytes) });
  try {
    await h.attach();
    for (const ch of "abcdefgh") h.session.input(key(ch), ch);
    for (const ch of "xyz") h.session.input(key(ch), ch);
    await flush();
    expect(h.writes).toHaveLength(8);
    h.writes[0]!.reply.resolve({ sequence: 1 });
    await flush();
    expect(h.writes).toHaveLength(9);
    expect(h.writes[8]!.sequence).toBe(9);
    expect(h.writes[8]!.data).toEqual([...key("xyz")]);
    // Echo positions are input bytes, whatever the framing: sequence 9 ends at byte 11.
    await h.emit(terminal(output(11, "abcdefghxyz", 9)));
    expect(fences).toEqual([11]);
  } finally { h.session.dispose(); }
});

test("out-of-order write replies do not reorder or duplicate input", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    for (const ch of "abc") h.session.input(key(ch), ch);
    await flush();
    // The server held 3 until 1 and 2 arrived.
    h.writes[2]!.reply.resolve({ sequence: 0 });
    await flush();
    h.writes[0]!.reply.resolve({ sequence: 1 });
    h.writes[1]!.reply.resolve({ sequence: 3 });
    await flush();
    await h.emit(terminal(inputState(3)));
    h.session.input(key("d"), "d");
    await flush();
    expect(h.writes.map(w => [w.sequence, String.fromCharCode(...w.data)])).toEqual([[1, "a"], [2, "b"], [3, "c"], [4, "d"]]);
  } finally { h.session.dispose(); }
});

test("lost acknowledgements with three frames in flight resend only frames above the stream's accepted sequence, with identical data", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    h.session.input(key("one"), "one"); h.session.input(key("€"), "€"); h.session.input(key("three"), "three");
    await flush();
    for (const write of h.writes) write.reply.reject(offline());
    await flush();
    expect(h.state().reconnecting).toBe(true);
    await h.emit({ kind: "interrupted", reason: "connection lost" });
    // Input is refused while reconnecting rather than queued behind unknown state.
    h.session.input(key("late"), "late");
    // The resumed stream reports that the server admitted frame 1 before the drop.
    await h.emit(terminal(inputState(1)));
    expect(h.state().reconnecting).toBe(false);
    expect(h.writes.map(w => ({ sequence: w.sequence, data: w.data }))).toEqual([
      { sequence: 1, data: [...key("one")] },
      { sequence: 2, data: [...key("€")] },
      { sequence: 3, data: [...key("three")] },
      { sequence: 2, data: [...key("€")] },
      { sequence: 3, data: [...key("three")] },
    ]);
    // Only the recovered stream resends the size; opening never did.
    expect(h.calls.filter(c => c.command === "terminal.resize")).toHaveLength(1);
  } finally { h.session.dispose(); }
});

test("backpressure on a middle frame retries it with the same sequence and keeps later frames", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    for (const ch of "abc") h.session.input(key(ch), ch);
    await flush();
    h.writes[0]!.reply.resolve({ sequence: 1 });
    h.writes[1]!.reply.reject(backpressure());
    h.writes[2]!.reply.resolve({ sequence: 1 });
    await flush();
    // Blocked: new input waits instead of growing the server's held set.
    h.session.input(key("d"), "d");
    await flush();
    expect(h.sequences()).toEqual([1, 2, 3]);
    vi.advanceTimersByTime(50);
    await flush();
    expect(h.writes.map(w => [w.sequence, String.fromCharCode(...w.data)])).toEqual([[1, "a"], [2, "b"], [3, "c"], [2, "b"], [4, "d"]]);
  } finally { h.session.dispose(); }
});

test("interrupt with frames in flight uses lastSent+1, fences and coalesces repeated Ctrl+C", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    h.session.input(new Uint8Array(12000).fill(97));
    await flush();
    expect(h.sequences()).toEqual([1, 2, 3]);
    void h.session.interrupt(); void h.session.interrupt();
    await flush();
    expect(h.interrupts.map(i => i.sequence)).toEqual([4, 4]);
    // Input typed while the interrupt is pending waits for it.
    h.session.input(key("q"), "q");
    await flush();
    expect(h.writes).toHaveLength(3);
    for (const write of h.writes) write.reply.resolve({ sequence: 3 });
    h.interrupts[0]!.reply.resolve({ sequence: 4 });
    await flush();
    expect(h.writes.map(w => w.sequence)).toEqual([1, 2, 3, 5]);
    expect(h.writes[3]!.data).toEqual([...key("q")]);
  } finally { h.session.dispose(); }
});

test("queue bound counts in-flight bytes", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    h.session.input(new Uint8Array(4096));
    await flush();
    h.session.input(new Uint8Array(256 * 1024 - 4096));
    expect(h.state().warning).toBe("");
    h.session.input(new Uint8Array([1]));
    expect(h.state().warning).toContain("not sent");
    // Only one window of frames went out; the rest is queued.
    await flush();
    expect(h.writes.map(w => w.data.length)).toEqual(Array(8).fill(4096));
  } finally { h.session.dispose(); }
});

test("exit item discards pending input and ends", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    h.session.input(new Uint8Array(100 * 1024));
    await flush();
    const sent = h.writes.length;
    await h.emit(terminal(output(5, "bye\r\n"), { type: "exited", offset: 5 }));
    expect(h.state().exited).toBe(true);
    for (const write of h.writes) write.reply.resolve({ sequence: write.sequence });
    await flush();
    h.session.input(key("x"), "x");
    await h.emit({ kind: "ended", end: { reason: "completed" } });
    expect(h.writes).toHaveLength(sent);
    expect(h.outputs).toEqual(["bye\r\n"]);
    expect(h.state().error).toBe("");
  } finally { h.session.dispose(); }
});

test("reconnect reopens the stream after the rendered offset", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    await h.emit(terminal({ type: "reset", reason: "initial", offset: 6, data: "prompt" }, output(10, " ok\n")));
    await h.emit(failedEnd("unavailable", "machine.offline"));
    expect(h.state().reconnecting).toBe(true);
    vi.advanceTimersByTime(1000);
    await flush();
    expect(h.opens.map(o => o.after)).toEqual([null, 10]);
    // Output the client already rendered is not rendered twice.
    await h.emit(terminal(output(10, " ok\n"), output(13, "new")));
    expect(h.outputs).toEqual(["prompt", " ok\n", "new"]);
    expect(h.state().reconnecting).toBe(false);
    // A missing terminal is final.
    await h.emit(failedEnd("input", "terminal.missing"));
    vi.advanceTimersByTime(5000);
    await flush();
    expect(h.opens).toHaveLength(2);
    expect(h.state().error).toBe("terminal.missing");
  } finally { h.session.dispose(); }
});

test("render backlog over 4 MiB closes and resumes from the rendered offset", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    const release = h.block();
    const chunk = "x".repeat(1024 * 1024);
    await h.emit(terminal(output(1024 * 1024, chunk)));
    await h.emit(terminal(...[2, 3, 4].map(n => output(n * 1024 * 1024, chunk))));
    expect(h.closes).toEqual([]);
    await h.emit(terminal(output(4 * 1024 * 1024 + 1, "y")));
    expect(h.closes).toEqual([1]);
    release();
    await flush();
    expect(h.outputs.join("").length).toBe(4 * 1024 * 1024 + 1);
    expect(h.opens.map(o => o.after)).toEqual([null, 4 * 1024 * 1024 + 1]);
  } finally { h.session.dispose(); }
});

test("reset item clears the renderer before writing", async () => {
  const h = streamHarness({ reset: () => h.outputs.push("<reset>") });
  try {
    await h.attach();
    await h.emit(terminal(output(3, "old")));
    await h.emit(terminal({ type: "reset", reason: "pruned", offset: 2048, data: "kept" }));
    expect(h.outputs).toEqual(["old", "<reset>", "kept"]);
  } finally { h.session.dispose(); }
});

test("frames held behind a delayed lower frame keep the window bounded by the accepted watermark", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    h.session.input(new Uint8Array(100 * 1024).fill(97));
    await flush();
    expect(h.sequences()).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
    // Frame 1 is delayed; the server holds 2..8 and reports nothing admitted in order.
    for (const write of h.writes.slice(1)) write.reply.resolve({ sequence: 0 });
    await flush();
    vi.advanceTimersByTime(1000);
    await flush();
    expect(Math.max(...h.sequences())).toBe(8);
    // Releasing frame 1 admits everything held; the rest drains in order.
    h.writes[0]!.reply.resolve({ sequence: 8 });
    let answered = 8;
    for (let round = 0; round < 10 && answered < h.writes.length + 1; round++) {
      await flush();
      for (const write of h.writes.slice(answered)) write.reply.resolve({ sequence: write.sequence });
      answered = h.writes.length;
    }
    await flush();
    expect(h.sequences()).toEqual(Array.from({ length: 25 }, (_, i) => i + 1));
    expect(h.writes.reduce((sum, w) => sum + w.data.length, 0)).toBe(100 * 1024);
    expect(h.state().error).toBe("");
  } finally { h.session.dispose(); }
});

test("an interrupt while frames are held stays within the server's interrupt window", async () => {
  const h = streamHarness();
  try {
    await h.attach();
    h.session.input(new Uint8Array(100 * 1024).fill(97));
    await flush();
    for (const write of h.writes.slice(1)) write.reply.resolve({ sequence: 0 });
    await flush();
    void h.session.interrupt();
    await flush();
    // TERMINAL_INPUT_WINDOW (16) + 1 above the admitted sequence (0).
    expect(h.interrupts.map(i => i.sequence)).toEqual([9]);
    h.interrupts[0]!.reply.resolve({ sequence: 9 });
    h.session.input(key("z"), "z");
    await flush();
    expect(h.writes.at(-1)!.sequence).toBe(10);
    expect(h.state().error).toBe("");
  } finally { h.session.dispose(); }
});

test("settled positions are pruned without output, and later positions stay exact", async () => {
  const fences: number[] = [];
  const settled: number[] = [];
  const h = streamHarness({ outputFence: bytes => fences.push(bytes), inputState: state => settled.push(state.settledBytes) });
  const positions = h.session as unknown as { ends: unknown[]; head: number };
  try {
    await h.attach();
    // A silent reader: frames settle, but no output item ever advances a fence.
    for (let n = 1; n <= 500; n++) {
      h.session.input(key("ab"), "ab");
      await flush();
      h.writes.at(-1)!.reply.resolve({ sequence: n });
      await h.emit(terminal(inputState(n)));
    }
    expect(positions.ends.length - positions.head).toBe(0);
    expect(positions.ends.length).toBeLessThanOrEqual(2);
    expect(settled.at(-1)).toBe(1000);
    // A fence at or below the pruned watermark maps to its byte; later ones stay exact.
    h.session.input(key("c"), "c");
    await flush();
    await h.emit(terminal(output(3, "abc", 400), output(4, "c", 501)));
    expect(fences).toEqual([1000, 1001]);
  } finally { h.session.dispose(); }
});

test("each output item's discipline reaches the fence hook before that output is written", async () => {
  const events: string[] = [];
  const h = streamHarness({ outputFence: (bytes, discipline) => events.push(`fence ${bytes} ${JSON.stringify(discipline)}`) });
  const write = h.outputs.push.bind(h.outputs);
  h.outputs.push = (...data: string[]) => { for (const chunk of data) events.push(`write ${chunk}`); return write(...data); };
  try {
    await h.attach();
    h.session.input(key("a"), "a");
    await flush();
    // A password prompt: the server sampled ECHO off just before reading it.
    const silent = { canonical: true, echo: false, echo_erase: true, erase: null };
    await h.emit(terminal(output(1, "a", 1), output(11, "Password: ", 1, silent)));
    expect(events).toEqual([
      `fence 1 ${JSON.stringify({ canonical: true, echo: true, echoErase: true, erase: 0x7f })}`,
      "write a",
      `fence 1 ${JSON.stringify({ canonical: true, echo: false, echoErase: true, erase: null })}`,
      "write Password: ",
    ]);
  } finally { h.session.dispose(); }
});
