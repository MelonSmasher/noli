// Stream events reach this webview in batches it pulls from the shell. Each
// pull carries the sequence number of the last batch applied, which is the
// acknowledgement: the shell holds one unacknowledged batch per webview and
// stops reading this webview's streams once its outbox is full. A page that
// stops pulling (hidden, frozen, busy) therefore holds a bounded backlog;
// durable streams resume from their cursor and live state is resent when
// the server's buffer overflows. See crates/noli-client/src/delivery.rs.
import type { StreamBatch, StreamEnvelope } from "@melonsmasher/noli-contracts";

/** Applies one envelope; a returned promise is awaited before acknowledging. */
export type StreamListener = (envelope: StreamEnvelope) => void | Promise<void>;
/** Sees envelopes after they are applied; best effort. */
export type StreamObserver = (envelope: StreamEnvelope) => void;

export interface DeliveryTransport {
  /** Registers this page as the consumer; replaces a previous page's. */
  attach(): Promise<unknown>;
  /** The batch after `applied`, or null once this page is no longer the consumer. */
  next(applied: number): Promise<StreamBatch | null>;
  /** Resolves when the page may present the applied batch and pull again. */
  yieldFrame(): Promise<void>;
  /** Waits before retrying a failed pull. */
  sleep(ms: number): Promise<void>;
}

/** Delays between failed pulls; the last repeats. */
const RETRY_MS = [50, 200, 1000] as const;

export class StreamDelivery {
  #apply: StreamListener | null = null;
  #failed: (error: unknown) => void = () => {};
  #observers = new Set<StreamObserver>();
  #started: Promise<void> | null = null;
  #applied = 0;

  constructor(private readonly transport: DeliveryTransport) {}

  /**
   * Starts delivery to the authoritative consumer (the app store): attaches
   * this page and pulls until the shell detaches it. A batch is
   * acknowledged only after `apply` returned (or its promise resolved) for
   * every envelope in it, in order. When
   * `apply` throws, the batch is left unacknowledged, delivery stops and
   * `failed` is called: retrying would apply the envelopes before the
   * failure twice, so recovery is a reload, which reattaches the page and
   * resnapshots every stream. The shell keeps the backlog bounded meanwhile.
   */
  start(apply: StreamListener, failed: (error: unknown) => void): Promise<void> {
    this.#apply = apply;
    this.#failed = failed;
    if (!this.#started) {
      this.#started = this.transport.attach().then(() => {
        void this.#run();
      });
      this.#started.catch(() => { this.#started = null; });
    }
    return this.#started;
  }

  /** Adds a best-effort observer; its errors are logged and never block delivery. */
  observe(listener: StreamObserver): () => void {
    this.#observers.add(listener);
    return () => { this.#observers.delete(listener); };
  }

  async #run(): Promise<void> {
    let failures = 0;
    for (;;) {
      let batch: StreamBatch | null;
      try {
        // A lost response is recovered by asking again with the same number.
        batch = await this.transport.next(this.#applied);
        failures = 0;
      } catch (error) {
        console.error("Stream delivery failed; retrying", error);
        await this.transport.sleep(RETRY_MS[Math.min(failures++, RETRY_MS.length - 1)] ?? 1000);
        continue;
      }
      if (batch === null) return;
      // The shell repeats the unacknowledged batch when a response was lost
      // after it was applied; never apply a batch twice.
      if (batch.seq > this.#applied) {
        try {
          for (const envelope of batch.envelopes) {
            const applying = this.#apply?.(envelope);
            if (applying) await applying;
          }
        } catch (error) {
          this.#failed(error);
          return;
        }
        this.#applied = batch.seq;
        for (const envelope of batch.envelopes) {
          for (const observer of this.#observers) {
            try {
              observer(envelope);
            } catch (error) {
              console.error("Stream observer failed", error);
            }
          }
        }
      }
      // Present the batch before asking for the next one, so input and
      // rendering run between batches however fast events arrive.
      await this.transport.yieldFrame();
    }
  }
}

/** One frame when visible; a macrotask when hidden, where frames don't run. */
export function yieldFrame(): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  if (typeof document !== "undefined" && document.visibilityState === "visible" && typeof requestAnimationFrame === "function") {
    requestAnimationFrame(() => resolve());
  } else {
    setTimeout(resolve, 0);
  }
  return promise;
}
