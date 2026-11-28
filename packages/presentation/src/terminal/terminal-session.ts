import type { ErrorClass, StreamEvent, StreamRequest, TerminalDiscipline, TerminalInputState, TerminalItem, UiCommand, UiCommandResult, UiError } from "@melonsmasher/noli-contracts";
import type { Discipline } from "./terminal-prediction";

const QUEUE_LIMIT = 256 * 1024;
const FRAME_SIZE = 4096;
/** Input frames, and bytes, in flight at once; the server's reorder window is wider. */
const INPUT_WINDOW = 8;
const INFLIGHT_BYTES = 64 * 1024;
/** Retry delay for frames the server or connection refused for load. */
const RETRY_MS = 50;
/** Delay before reopening a stream whose open or connection failed. */
const REOPEN_MS = 1000;
/** Output handed to the renderer but not yet parsed before the stream pauses. */
const RENDER_BACKLOG = 4 * 1024 * 1024;

/** Sends one command to a machine and resolves with its matching result variant. */
export type TerminalCall = <C extends UiCommand>(machineId: string, command: C) => Promise<Extract<UiCommandResult, { command: C["command"] }>>;

/**
 * What a session needs from its host. `call` and `failed` reject with an
 * `Error` carrying the contract `UiError`'s `class` and `code`; anything else
 * is treated as a permanent failure. Members are called as methods of the
 * host, so wrap globals such as `setTimeout` rather than passing them bare.
 */
export interface TerminalHost {
  call: TerminalCall;
  /** Opens a stream; resolves with its id, or `null` if it ended before opening. */
  open(machineId: string, request: StreamRequest, handler: (event: StreamEvent) => void, failed?: (error: unknown) => void): Promise<number | null>;
  close(machineId: string, streamId: number): void;
  setTimeout(run: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
  /** Monotonic milliseconds, for write round trips. */
  now(): number;
}

export interface TerminalSessionState {
  error: string;
  reconnecting: boolean;
  exited: boolean;
  warning: string;
}

/** Input positions are cumulative bytes passed to `input`, independent of framing. */
export interface TerminalHooks {
  /** The renderer must be cleared: the next output replaces everything. */
  reset?(): void;
  /** `text` is the typed string, or `null` for binary input (mouse reports), which is never predicted. */
  inputQueued?(text: string | null, end: number): void;
  /**
   * Before the output chunk `data` is rendered: input through `bytes` was in
   * the PTY before it was read, and `discipline` was the PTY's just before that read.
   */
  outputFence?(bytes: number, discipline: Discipline, data: string): void;
  /** After all earlier output was parsed. */
  inputState?(state: { settledBytes: number; mutedBytes: number; discipline: Discipline }): void;
  /** Round trip of a first-try write. */
  rtt?(ms: number): void;
  /** The server has no terminal stream: prediction must stay off. */
  legacy?(): void;
}

/**
 * A frame stays here until `accepted` reaches it, even once acknowledged: the
 * server may hold it behind a missing lower frame, and it still occupies the
 * window. Only refused (`blocked`) or `uncertain` frames are resent.
 */
interface Frame { data: Uint8Array; sentAt: number; retried: boolean; blocked: boolean; uncertain: boolean }

function camelDiscipline({ canonical, echo, echo_erase: echoErase, erase }: TerminalDiscipline): Discipline {
  return { canonical, echo, echoErase, erase: erase ?? null };
}

/** The contract fields of a host failure, or null for any other error. */
function failureOf(error: unknown): Pick<UiError, "class" | "code"> | null {
  if (!(error instanceof Error)) return null;
  const { class: errorClass, code } = error as Error & Partial<Record<"class" | "code", unknown>>;
  return typeof errorClass === "string" && typeof code === "string" ? { class: errorClass as ErrorClass, code } : null;
}

/** A stream's `failed` end as the error the host would have thrown. */
function streamFailure(payload: UiError): Error & Pick<UiError, "class" | "code"> {
  return Object.assign(new Error(payload.message), { name: "UiError", class: payload.class, code: payload.code });
}

/**
 * One PTY attached over the terminal stream: output is pushed and rendered by
 * byte offset (a reopened stream resumes after the last rendered byte), and
 * input is pipelined in numbered frames that the server admits strictly in
 * order. Frames whose acknowledgement was lost are resent with the same number
 * and bytes, so input stays exactly-once across reconnects.
 */
export class TerminalSession {
  private stopped = false;
  private id: string | null = null;
  private offset = 0;
  /** Whether anything was rendered, so a reopen resumes `after: offset`. */
  private rendered = false;
  get terminalId(): string | null { return this.id; }
  private mark: string | null = null;
  /**
   * The secret of this terminal's shell-integration marks, once opened;
   * `null` without integration (marks are then never trusted).
   */
  get shellMark(): string | null { return this.mark; }
  private queue: Uint8Array[] = [];
  private queuedBytes = 0;
  private interruptSequence: number | null = null;
  private resizeTimer: unknown;
  private dimensions: { cols: number; rows: number };
  private state: TerminalSessionState = { error: "", reconnecting: false, exited: false, warning: "" };

  // Stream mode.
  private streamId: number | null = null;
  private opening = false;
  /** Set by the first `input` item: sequences continue from the server's. */
  private attached = false;
  /** Items are applied strictly in order, each after the previous output was parsed. */
  private chain: Promise<void> = Promise.resolve();
  private backlog = 0;
  /** Closed because the renderer fell behind; reopens once it catches up. */
  private paused = false;
  private reopenTimer: unknown;
  private lastSent = 0;
  private accepted = 0;
  private inflight = new Map<number, Frame>();
  private inflightBytes = 0;
  private blocked = false;
  private retryTimer: unknown;
  private interruptWanted = false;
  private interruptUncertain = false;
  /** Input bytes accepted by `input`, and those taken off the queue (sent or discarded). */
  private inputEnd = 0;
  private consumed = 0;
  /**
   * Input byte position after each frame, by strictly increasing sequence,
   * from `head` on. `base` is the newest entry pruned: every sequence at or
   * below the settled watermark maps to it, as no later fence or settlement can
   * name a lower one.
   */
  private ends: { sequence: number; end: number }[] = [];
  private head = 0;
  private base = { sequence: 0, end: 0 };
  private muted = { sequence: 0, bytes: 0 };

  // Legacy mode.
  private legacy = false;
  private sequence = 0;
  private writing = false;
  private uncertain: { sequence: number; data: number[] } | null = null;
  private timer: unknown;

  constructor(
    private machineId: string,
    private threadId: string,
    cols: number,
    rows: number,
    private output: (data: string) => Promise<void>,
    private changed: (state: TerminalSessionState) => void,
    private host: TerminalHost,
    private hooks: TerminalHooks = {},
    /** Ask the server to start the shell with shell integration. */
    private shellIntegration = true,
  ) { this.dimensions = { cols, rows }; }

  private publish(update: Partial<TerminalSessionState>) {
    this.state = { ...this.state, ...update };
    if (!this.stopped) this.changed(this.state);
  }

  private recoverable(error: unknown): boolean {
    const failure = failureOf(error);
    return failure !== null && (failure.class === "transport" || failure.class === "unavailable")
      && !["machine.removed", "session_revoked", "session_expired"].includes(failure.code);
  }

  private failure(error: unknown): boolean {
    if (this.stopped) return false;
    if (this.recoverable(error)) { this.publish({ reconnecting: true }); return true; }
    this.publish({ error: error instanceof Error ? error.message : String(error), reconnecting: false });
    return false;
  }

  async start() {
    try {
      const opened = this.dimensions;
      const { result } = await this.host.call(this.machineId, { command: "terminal.open", thread_id: this.threadId, ...opened, shell_integration: this.shellIntegration });
      this.id = result.terminal_id;
      this.mark = result.shell_mark ?? null;
      if (this.stopped) { await this.close(); return; }
      // The PTY already has the size it was opened with. A resize made while
      // opening was held until it existed; it never delays the stream.
      if (this.dimensions !== opened) void this.sendResize();
      await this.openStream();
      // A server without the stream switches to legacy mode, and polls once, before this resolves.
      await this.chain;
    } catch (error) {
      if (!this.stopped) this.publish({ error: error instanceof Error ? error.message : String(error), reconnecting: false });
    }
  }

  /** `text` is what was typed, for prediction; omit it for binary input. */
  input(data: Uint8Array, text: string | null = null) {
    if (this.stopped || this.state.exited || this.state.reconnecting) return;
    if (this.state.error) return;
    const pending = this.legacy ? (this.uncertain?.data.length ?? 0) : this.inflightBytes;
    if (this.queuedBytes + pending + data.length > QUEUE_LIMIT) {
      // Reject the whole new input rather than silently truncating a paste.
      this.publish({ warning: "Terminal input queue is full. This input was not sent; Ctrl+C cancels the pending paste." });
      return;
    }
    this.publish({ warning: "" });
    for (let start = 0; start < data.length; start += FRAME_SIZE) this.queue.push(data.slice(start, start + FRAME_SIZE));
    this.queuedBytes += data.length;
    if (this.legacy) { void this.drain(); return; }
    this.inputEnd += data.length;
    this.hooks.inputQueued?.(text, this.inputEnd);
    this.pump();
  }

  async interrupt() {
    if (this.stopped || !this.id || this.state.exited) return;
    if (this.legacy) return this.legacyInterrupt();
    this.consumed += this.queuedBytes;
    this.queue = []; this.queuedBytes = 0;
    this.publish({ error: "", warning: "" });
    // Nothing was sent yet; the server's sequence is needed to number the interrupt.
    if (!this.attached) { this.interruptWanted = true; return; }
    // Coalesce repeated Ctrl+C until the outstanding interrupt is acknowledged.
    if (this.interruptSequence === null) {
      this.interruptSequence = this.lastSent + 1;
      this.ends.push({ sequence: this.interruptSequence, end: this.consumed });
    } else if (this.ends.at(-1)?.sequence === this.interruptSequence) {
      // Pumping stops while an interrupt is pending, so the last position is the interrupt's.
      this.ends.at(-1)!.end = this.consumed;
    }
    // The interrupt fences every frame up to it: those not yet applied never will be.
    this.inflight.clear(); this.inflightBytes = 0;
    this.blocked = false; this.host.clearTimeout(this.retryTimer); this.retryTimer = undefined;
    await this.signal();
  }

  private async signal() {
    const sequence = this.interruptSequence;
    if (sequence === null || !this.id || this.stopped) return;
    this.interruptUncertain = false;
    try {
      const { result } = await this.host.call(this.machineId, { command: "terminal.interrupt", terminal_id: this.id, sequence });
      if (this.stopped) return;
      this.advance(result.sequence);
      this.lastSent = Math.max(this.lastSent, sequence);
      if (this.interruptSequence === sequence) this.interruptSequence = null;
      this.pump();
    } catch (error) {
      if (this.interruptSequence !== sequence) return;
      if (this.recoverable(error)) { this.interruptUncertain = true; this.publish({ reconnecting: true }); return; }
      this.failure(error);
    }
  }

  private ready(): boolean {
    return !this.stopped && this.id !== null && this.attached && !this.state.exited && !this.state.error
      && !this.state.reconnecting && this.interruptSequence === null && !this.blocked;
  }

  /** Sends queued input while the window has room, merging queued chunks into frames of up to 4 KiB. */
  private pump() {
    if (this.legacy) { void this.drain(); return; }
    if (!this.ready()) return;
    // Bounded by the in-order watermark, not by replies: held frames count, so
    // nothing goes beyond the server's reorder window.
    while (this.lastSent - this.accepted < INPUT_WINDOW && this.inflightBytes < INFLIGHT_BYTES && this.queue.length > 0) {
      // Queued chunks are at most FRAME_SIZE, so every frame takes at least one.
      let size = this.queue[0]!.length, count = 1;
      while (count < this.queue.length && size + this.queue[count]!.length <= FRAME_SIZE) size += this.queue[count++]!.length;
      const chunks = this.queue.splice(0, count);
      let data = chunks[0]!;
      if (count > 1) {
        data = new Uint8Array(size);
        let at = 0;
        for (const chunk of chunks) { data.set(chunk, at); at += chunk.length; }
      }
      this.queuedBytes -= size;
      this.consumed += size;
      const sequence = ++this.lastSent;
      this.ends.push({ sequence, end: this.consumed });
      const frame: Frame = { data, sentAt: 0, retried: false, blocked: false, uncertain: false };
      this.inflight.set(sequence, frame);
      this.inflightBytes += size;
      // Not awaited: frames are in flight together and the server orders them.
      void this.send(sequence, frame);
    }
  }

  private async send(sequence: number, frame: Frame) {
    if (!this.id) return;
    frame.sentAt = this.host.now();
    try {
      const { result } = await this.host.call(this.machineId, { command: "terminal.write", terminal_id: this.id, sequence, data: Array.from(frame.data) });
      if (this.stopped) return;
      if (this.inflight.get(sequence) === frame && !frame.retried) this.hooks.rtt?.(this.host.now() - frame.sentAt);
      // Admitted: applied, or held until the lower frames arrive.
      this.advance(result.sequence);
      this.pump();
    } catch (error) {
      if (this.stopped || this.inflight.get(sequence) !== frame) return;
      const code = failureOf(error)?.code;
      if (code === "terminal.backpressure" || code === "limit.requests") {
        frame.blocked = true;
        this.blocked = true;
        this.retryTimer ??= this.host.setTimeout(() => { this.retryTimer = undefined; this.retryBlocked(); }, RETRY_MS);
        return;
      }
      // The server may or may not have it: resent once the stream reports what it accepted.
      if (this.recoverable(error)) { frame.uncertain = true; this.publish({ reconnecting: true }); return; }
      this.failure(error);
    }
  }

  private forget(sequence: number, frame: Frame) {
    this.inflight.delete(sequence);
    this.inflightBytes -= frame.data.length;
  }

  /** The server admitted everything through `accepted` in order. */
  private advance(accepted: number) {
    if (accepted <= this.accepted) return;
    this.accepted = accepted;
    this.lastSent = Math.max(this.lastSent, accepted);
    for (const [sequence, frame] of this.inflight) if (sequence <= accepted) this.forget(sequence, frame);
  }

  /** Resends refused frames with their sequence and bytes, lowest first. */
  private retryBlocked() {
    if (this.stopped || this.state.reconnecting || this.state.exited || this.state.error) return;
    this.blocked = false;
    this.host.clearTimeout(this.retryTimer); this.retryTimer = undefined;
    for (const [sequence, frame] of this.inflight) {
      if (!frame.blocked) continue;
      frame.blocked = false;
      frame.retried = true;
      void this.send(sequence, frame);
    }
    this.pump();
  }

  /** Input byte position reached by `sequence`. */
  private endByte(sequence: number): number {
    let low = this.head, high = this.ends.length;
    while (low < high) {
      const mid = (low + high) >>> 1;
      if (this.ends[mid]!.sequence <= sequence) low = mid + 1;
      else high = mid;
    }
    return low > this.head ? this.ends[low - 1]!.end : this.base.end;
  }

  /** Forgets positions at or below `settled`; compacts once half the array is dead. */
  private prune(settled: number) {
    while (this.head < this.ends.length && this.ends[this.head]!.sequence <= settled) this.base = this.ends[this.head++]!;
    if (this.head * 2 >= this.ends.length) { this.ends.splice(0, this.head); this.head = 0; }
  }

  private applyInput(state: TerminalInputState) {
    if (!this.attached) {
      this.attached = true;
      // An existing PTY: our sequences continue after what it already accepted.
      if (this.lastSent < state.accepted) { this.lastSent = state.accepted; this.base = { sequence: state.accepted, end: this.consumed }; }
    }
    this.advance(state.accepted);
    if (this.interruptSequence !== null && this.accepted >= this.interruptSequence) this.interruptSequence = null;

    const settledBytes = this.endByte(state.settled);
    if (state.muted !== this.muted.sequence) this.muted = { sequence: state.muted, bytes: this.endByte(state.muted) };
    this.hooks.inputState?.({ settledBytes, mutedBytes: this.muted.bytes, discipline: camelDiscipline(state.discipline) });
    // Later output was read after this settlement, so its fence is at least
    // `settled`: positions at or below it are no longer needed.
    this.prune(state.settled);

    if (this.interruptWanted) { this.interruptWanted = false; void this.interrupt(); return; }
    if (this.interruptSequence !== null) { if (this.interruptUncertain) void this.signal(); return; }
    for (const [sequence, frame] of this.inflight) {
      if (!frame.uncertain) continue;
      frame.uncertain = false;
      frame.retried = true;
      void this.send(sequence, frame);
    }
    if (this.blocked) this.retryBlocked();
    else this.pump();
  }

  private async openStream() {
    if (this.stopped || !this.id || this.legacy || this.streamId !== null || this.opening || this.state.exited) return;
    this.host.clearTimeout(this.reopenTimer); this.reopenTimer = undefined;
    this.opening = true;
    let ended = false;
    const id = await this.host.open(
      this.machineId,
      { stream: "terminal", terminal_id: this.id, after: this.rendered ? this.offset : null },
      event => { if (event.kind === "ended") ended = true; this.onEvent(event); },
      error => {
        if (this.stopped) return;
        if (!this.failure(error)) return;
        this.reopenTimer = this.host.setTimeout(() => void this.openStream(), REOPEN_MS);
      },
    );
    this.opening = false;
    if (id === null || ended) return;
    if (this.stopped || this.paused) { this.host.close(this.machineId, id); return; }
    this.streamId = id;
  }

  private onEvent(event: StreamEvent) {
    if (this.stopped) return;
    let size = 0;
    if (event.kind === "items") {
      for (const item of event.items) if (item.stream === "terminal" && "data" in item.item) size += item.item.data.length;
      this.backlog += size;
      if (this.backlog > RENDER_BACKLOG && this.streamId !== null && !this.paused) {
        // Credit tops up when the shell reads, not when xterm paints: stop the stream here.
        this.paused = true;
        this.host.close(this.machineId, this.streamId);
        this.streamId = null;
      }
    } else if (event.kind === "ended") {
      this.streamId = null;
    }
    this.chain = this.chain.then(() => this.apply(event, size)).catch(error => { this.failure(error); });
  }

  private async apply(event: StreamEvent, size: number) {
    if (this.stopped) return;
    if (event.kind === "interrupted") { this.publish({ reconnecting: true }); return; }
    if (event.kind === "ended") return this.ended(event.end);
    const recovered = this.state.reconnecting;
    if (recovered) this.publish({ reconnecting: false });
    for (const entry of event.items) {
      if (entry.stream !== "terminal") continue;
      await this.item(entry.item);
      if (this.stopped || this.state.exited) return;
    }
    this.backlog -= size;
    if (recovered) { void this.sendResize(); this.pump(); }
    if (this.paused && this.backlog === 0) { this.paused = false; void this.openStream(); }
  }

  private async item(item: TerminalItem) {
    switch (item.type) {
      case "reset":
        this.hooks.reset?.();
        await this.output(item.data);
        this.offset = item.offset; this.rendered = true;
        return;
      case "output":
        if (this.rendered && item.offset <= this.offset) return;
        this.hooks.outputFence?.(this.endByte(item.echo_fence), camelDiscipline(item.discipline), item.data);
        await this.output(item.data);
        this.offset = item.offset; this.rendered = true;
        return;
      case "input":
        this.applyInput(item);
        return;
      case "exited":
        this.exit();
        return;
    }
  }

  private async ended(end: Extract<StreamEvent, { kind: "ended" }>["end"]) {
    switch (end.reason) {
      case "completed":
        if (!this.state.exited) this.exit();
        return;
      case "cancelled":
        return;
      case "overflow":
        return this.openStream();
      case "failed": {
        const error = streamFailure(end.error);
        if (error.code === "terminal.stream_unsupported") return this.enterLegacy();
        if (error.code !== "terminal.missing" && this.failure(error)) {
          this.reopenTimer = this.host.setTimeout(() => void this.openStream(), REOPEN_MS);
          return;
        }
        this.publish({ error: error.message, reconnecting: false });
      }
    }
  }

  private exit() {
    this.queue = []; this.queuedBytes = 0;
    this.inflight.clear(); this.inflightBytes = 0;
    this.interruptSequence = null; this.interruptWanted = false;
    this.host.clearTimeout(this.retryTimer); this.host.clearTimeout(this.reopenTimer);
    this.publish({ reconnecting: false, exited: true });
  }

  /**
   * Legacy mode: servers without `terminal.stream`. Remove when the minimum
   * supported server includes #143. Output is polled and input is
   * stop-and-wait (one frame in flight); prediction stays off, as there is no
   * echo acknowledgement.
   */
  private async enterLegacy() {
    this.legacy = true;
    this.streamId = null;
    this.hooks.legacy?.();
    // Only a server restarted without the stream gets here after attaching; its PTY is gone.
    this.sequence = this.accepted;
    this.inflight.clear(); this.inflightBytes = 0;
    this.blocked = false; this.host.clearTimeout(this.retryTimer);
    await this.poll();
    if (this.interruptWanted) { this.interruptWanted = false; void this.legacyInterrupt(); }
  }

  private async legacyInterrupt() {
    this.queue = []; this.queuedBytes = 0;
    this.publish({ error: "", warning: "" });
    // Coalesce repeated Ctrl+C until the outstanding interrupt is acknowledged.
    this.interruptSequence ??= Math.max(this.sequence, this.uncertain?.sequence ?? 0) + 1;
    this.uncertain = null;
    await this.sendInterrupt();
  }

  private async sendInterrupt() {
    const sequence = this.interruptSequence;
    if (sequence === null || !this.id || this.stopped) return;
    try {
      const { result } = await this.host.call(this.machineId, { command: "terminal.interrupt", terminal_id: this.id, sequence });
      if (this.stopped) return;
      this.sequence = Math.max(this.sequence, result.sequence);
      if (this.interruptSequence === sequence) this.interruptSequence = null;
      void this.drain();
    } catch (error) { this.failure(error); }
  }

  private async drain() {
    if (this.writing || this.stopped || !this.id || this.state.exited || this.state.error || this.state.reconnecting || this.interruptSequence !== null) return;
    this.writing = true;
    try {
      while (!this.stopped && !this.state.exited && !this.state.error && !this.state.reconnecting && this.interruptSequence === null) {
        if (!this.uncertain) {
          const data = this.queue.shift();
          if (!data) break;
          this.queuedBytes -= data.length;
          this.uncertain = { sequence: this.sequence + 1, data: Array.from(data) };
        }
        const frame = this.uncertain;
        try {
          const { result } = await this.host.call(this.machineId, { command: "terminal.write", terminal_id: this.id, ...frame });
          if (this.stopped) break;
          this.sequence = Math.max(this.sequence, result.sequence);
          if (this.uncertain === frame) this.uncertain = null;
        } catch (error) {
          if (failureOf(error)?.code === "terminal.backpressure") break;
          this.failure(error); break;
        }
      }
    } finally { this.writing = false; }
  }

  private async poll() {
    if (this.stopped || !this.id || this.state.error) return;
    try {
      const { result } = await this.host.call(this.machineId, { command: "terminal.read", terminal_id: this.id, after: this.offset });
      if (this.stopped) return;
      this.offset = result.offset;
      this.sequence = Math.max(this.sequence, result.input_sequence);
      if (this.uncertain && result.input_sequence >= this.uncertain.sequence) this.uncertain = null;
      if (this.interruptSequence !== null && result.input_sequence >= this.interruptSequence) this.interruptSequence = null;
      if (result.data) await this.output(result.data);
      if (this.stopped) return;
      const recovered = this.state.reconnecting;
      this.publish({ reconnecting: false, exited: result.exited });
      if (result.exited) {
        this.queue = []; this.queuedBytes = 0; this.uncertain = null; this.interruptSequence = null;
        return;
      }
      if (recovered) void this.sendResize();
      if (this.interruptSequence !== null) void this.sendInterrupt();
      else void this.drain();
    } catch (error) { if (!this.failure(error)) return; }
    if (!this.stopped && !this.state.exited) this.timer = this.host.setTimeout(() => void this.poll(), this.state.reconnecting ? 1000 : 60);
  }

  resize(cols: number, rows: number) {
    this.dimensions = { cols, rows };
    this.host.clearTimeout(this.resizeTimer);
    this.resizeTimer = this.host.setTimeout(() => void this.sendResize(), 40);
  }

  private async sendResize() {
    if (!this.id || this.stopped || this.state.error || this.state.reconnecting) return;
    try { await this.host.call(this.machineId, { command: "terminal.resize", terminal_id: this.id, ...this.dimensions }); }
    catch (error) { this.failure(error); }
  }

  private async close() {
    if (this.id) await this.host.call(this.machineId, { command: "terminal.close", terminal_id: this.id }).catch(() => {});
  }

  dispose() {
    this.stopped = true;
    this.host.clearTimeout(this.timer); this.host.clearTimeout(this.resizeTimer); this.host.clearTimeout(this.retryTimer); this.host.clearTimeout(this.reopenTimer);
    this.queue = []; this.queuedBytes = 0; this.uncertain = null;
    this.inflight.clear(); this.inflightBytes = 0;
    if (this.streamId !== null) { this.host.close(this.machineId, this.streamId); this.streamId = null; }
    void this.close();
  }
}
