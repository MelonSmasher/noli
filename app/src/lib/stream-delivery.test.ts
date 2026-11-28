import { describe, expect, test } from "bun:test";
import type { StreamBatch, StreamEnvelope } from "@melonsmasher/noli-contracts";
import { StreamDelivery, type DeliveryTransport } from "./stream-delivery";

function envelope(position: number): StreamEnvelope {
  return { machine_id: "m", stream_id: 1, event: { kind: "items", items: [{ stream: "thread", item: { type: "synced", position } }] } };
}

function position(e: StreamEnvelope): number {
  const item = e.event.kind === "items" ? e.event.items[0] : undefined;
  return item?.stream === "thread" && item.item.type === "synced" ? item.item.position : -1;
}

/**
 * A shell answering pulls from a script. Once the script is exhausted the
 * pull never resolves and `idle` resolves, so tests await the loop reaching
 * a pull rather than a duration.
 */
function shell(responses: Array<StreamBatch | null | Error>) {
  const asked: number[] = [];
  const frames: number[] = [];
  const idle = Promise.withResolvers<void>();
  const transport: DeliveryTransport = {
    attach: async () => null,
    next: async (applied) => {
      asked.push(applied);
      const response = responses.shift();
      if (response === undefined) {
        idle.resolve();
        return Promise.withResolvers<StreamBatch | null>().promise;
      }
      if (response === null) idle.resolve();
      if (response instanceof Error) throw response;
      return response;
    },
    yieldFrame: async () => { frames.push(asked.length); },
    sleep: async () => {},
  };
  return { transport, asked, frames, idle: idle.promise };
}

describe("stream delivery", () => {
  test("acknowledges a batch only by pulling after applying all of it, presenting in between", async () => {
    const seen: Array<[number, number]> = [];
    const { transport, asked, frames, idle } = shell([
      { seq: 1, envelopes: [envelope(1), envelope(2)] },
      { seq: 2, envelopes: [envelope(3)] },
    ]);
    // Each application records the acknowledgement last sent to the shell.
    await new StreamDelivery(transport).start((e) => { seen.push([position(e), asked.at(-1) ?? -1]); }, () => {});
    await idle;
    expect(seen).toEqual([[1, 0], [2, 0], [3, 1]]);
    expect(asked).toEqual([0, 1, 2]);
    expect(frames).toEqual([1, 2]);
  });

  test("a batch repeated after a lost response or failed pull is applied once", async () => {
    const applied: number[] = [];
    const first = { seq: 1, envelopes: [envelope(1)] };
    const { transport, asked, idle } = shell([first, new Error("ipc lost"), first, { seq: 2, envelopes: [envelope(2)] }]);
    await new StreamDelivery(transport).start((e) => { applied.push(position(e)); }, () => {});
    await idle;
    expect(applied).toEqual([1, 2]);
    expect(asked).toEqual([0, 1, 1, 1, 2]);
  });

  test("a store that throws leaves the batch unacknowledged and stops; observers never block", async () => {
    const applied: number[] = [];
    const observed: number[] = [];
    const failed = Promise.withResolvers<unknown>();
    const { transport, asked } = shell([
      { seq: 1, envelopes: [envelope(1)] },
      { seq: 2, envelopes: [envelope(2), envelope(3), envelope(4)] },
    ]);
    const delivery = new StreamDelivery(transport);
    delivery.observe(() => { throw new Error("observer bug"); });
    delivery.observe((e) => { observed.push(position(e)); });
    await delivery.start((e) => {
      if (position(e) === 3) throw new Error("store bug");
      applied.push(position(e));
    }, failed.resolve);
    expect(String(await failed.promise)).toContain("store bug");
    expect(applied).toEqual([1, 2]);
    // Observers saw only fully applied batches.
    expect(observed).toEqual([1]);
    // Batch 2 was never acknowledged.
    expect(asked).toEqual([0, 1]);
  });

  test("stops when the shell says this page is no longer the consumer", async () => {
    const { transport, asked, idle } = shell([{ seq: 1, envelopes: [] }, null]);
    await new StreamDelivery(transport).start(() => {}, () => {});
    await idle;
    expect(asked).toEqual([0, 1]);
  });
});
