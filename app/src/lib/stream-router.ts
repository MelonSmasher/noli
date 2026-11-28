import { clientClose, clientOpen } from "./api";
import type { StreamEnvelope, StreamEvent, StreamRequest } from "@melonsmasher/noli-contracts";

export type StreamHandler = (event: StreamEvent) => void;

const key = (machineId: string, streamId: number) => `${machineId}/${streamId}`;

/**
 * Routes the shell's stream envelopes to the handler of the stream they belong
 * to. An envelope can beat `client_open`'s reply. Such an envelope is not
 * buffered here: `route` waits until a pending open registers its stream (or
 * every pending open has settled), then applies or drops it. Delivery awaits
 * `route` before acknowledging, so an envelope is acknowledged only once its
 * handler has applied it, a handler that throws stops delivery, and an early
 * stream holds back delivery instead of growing a renderer-side queue.
 * Envelopes for a closed or ended stream, or one no pending open claims, are
 * dropped.
 */
export class StreamRouter {
  #routes = new Map<string, StreamHandler>();
  #closed = new Set<string>();
  /** Opens awaiting `client_open`'s reply; each settles after registering. */
  #pending = new Set<Promise<void>>();

  constructor(
    // Called through, not captured, so a test's module mock of `./api` applies.
    private openShell: (machineId: string, request: StreamRequest) => Promise<number> = (machineId, request) => clientOpen(machineId, request),
    private closeShell: (machineId: string, streamId: number) => Promise<unknown> = (machineId, streamId) => clientClose(machineId, streamId),
  ) {}

  /** Opens a stream; resolves with its id, or `null` after reporting a failure to `failed`. */
  open = async (machineId: string, request: StreamRequest, handler: StreamHandler, failed?: (error: unknown) => void): Promise<number | null> => {
    const settled = Promise.withResolvers<void>();
    this.#pending.add(settled.promise);
    try {
      const id = await this.openShell(machineId, request);
      const k = key(machineId, id);
      if (!this.#closed.has(k)) this.#routes.set(k, handler);
      return id;
    } catch (error) {
      failed?.(error);
      return null;
    } finally {
      this.#pending.delete(settled.promise);
      settled.resolve();
    }
  };

  close = (machineId: string, streamId: number): void => {
    const k = key(machineId, streamId);
    this.#routes.delete(k);
    this.#closed.add(k);
    // The stream is gone either way: a removed machine or a dropped connection
    // can make closing fail, and there is nothing left to undo.
    void this.closeShell(machineId, streamId).catch(() => {});
  };

  /**
   * Applies one envelope from the page's acknowledged stream delivery.
   * Returns a promise only when the envelope beat its stream's registration;
   * delivery awaits it before acknowledging. A handler's error propagates.
   */
  route = (envelope: StreamEnvelope): void | Promise<void> => {
    const k = key(envelope.machine_id, envelope.stream_id);
    if (this.#routes.has(k) || this.#closed.has(k) || this.#pending.size === 0) {
      this.#apply(k, envelope.event);
      return;
    }
    return this.#awaitRoute(k, envelope.event);
  };

  async #awaitRoute(k: string, event: StreamEvent): Promise<void> {
    while (!this.#routes.has(k) && !this.#closed.has(k) && this.#pending.size > 0) {
      await Promise.race(this.#pending);
    }
    this.#apply(k, event);
  }

  #apply(k: string, event: StreamEvent): void {
    const handler = this.#routes.get(k);
    if (!handler) return;
    if (event.kind === "ended") {
      this.#routes.delete(k);
      this.#closed.add(k);
    }
    handler(event);
  }
}

/** The app's one router, fed by the store's `startStreams` registration. */
export const streamRouter = new StreamRouter();
