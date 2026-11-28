/// <reference types="bun" />
import { expect, test } from "bun:test";
import { StreamRouter } from "./stream-router";
import { StreamDelivery } from "./stream-delivery";
import type { StreamBatch, StreamEnvelope, StreamEvent, StreamRequest } from "@melonsmasher/noli-contracts";

function shell() {
  const opened: { machineId: string; request: StreamRequest; reply: PromiseWithResolvers<number> }[] = [];
  const closed: number[] = [];
  const router = new StreamRouter(
    (machineId, request) => {
      const reply = Promise.withResolvers<number>();
      opened.push({ machineId, request, reply });
      return reply.promise;
    },
    async (_machineId, id) => { closed.push(id); },
  );
  return { router, opened, closed };
}

const interrupted = (reason: string): StreamEvent => ({ kind: "interrupted", reason });
const envelope = (machine_id: string, stream_id: number, event: StreamEvent): StreamEnvelope => ({ machine_id, stream_id, event });

test("an envelope that beats the open reply is applied, in order, only once its stream is routed", async () => {
  const { router, opened } = shell();
  const seen: StreamEvent[] = [];
  const opening = router.open("m", { stream: "server" }, event => seen.push(event));
  const first = router.route(envelope("m", 7, interrupted("first")));
  expect(first).toBeInstanceOf(Promise);
  expect(seen).toEqual([]);
  opened[0]!.reply.resolve(7);
  expect(await opening).toBe(7);
  await first;
  expect(seen).toEqual([interrupted("first")]);
  // Routed now: applied synchronously.
  expect(router.route(envelope("m", 7, interrupted("live")))).toBeUndefined();
  expect(seen.at(-1)).toEqual(interrupted("live"));
});

test("an envelope no pending open claims is dropped once opens settle; closed and ended streams drop later envelopes", async () => {
  const { router, opened, closed } = shell();
  const seen: StreamEvent[] = [];
  // Another machine's stream with the same id is a different stream.
  const opening = router.open("m", { stream: "server" }, event => seen.push(event));
  const elsewhere = router.route(envelope("other", 7, interrupted("elsewhere")));
  opened[0]!.reply.resolve(7);
  await opening;
  await elsewhere;
  expect(seen).toEqual([]);

  router.close("m", 7);
  expect(closed).toEqual([7]);
  router.route(envelope("m", 7, interrupted("late")));
  expect(seen).toEqual([]);

  const second = router.open("m", { stream: "settings" }, event => seen.push(event));
  opened[1]!.reply.resolve(2);
  await second;
  const ended: StreamEvent = { kind: "ended", end: { reason: "completed" } };
  router.route(envelope("m", 2, ended));
  router.route(envelope("m", 2, interrupted("after end")));
  expect(seen).toEqual([ended]);

  // A stream closed before its open reply arrives is never routed.
  const third = router.open("m", { stream: "server" }, event => seen.push(event));
  const early = router.route(envelope("m", 3, interrupted("early")));
  router.close("m", 3);
  opened[2]!.reply.resolve(3);
  await third;
  await early;
  expect(seen).toEqual([ended]);
});

test("a failed open reports the error and resolves null", async () => {
  const { router, opened } = shell();
  const errors: unknown[] = [];
  const opening = router.open("m", { stream: "server" }, () => {}, error => errors.push(error));
  opened[0]!.reply.reject(new Error("offline"));
  expect(await opening).toBeNull();
  expect(errors).toHaveLength(1);
});

test("delivery does not acknowledge an early envelope before its handler applies it, and a throwing early handler stops delivery", async () => {
  const { router, opened } = shell();
  const asked: number[] = [];
  const batches: StreamBatch[] = [{ seq: 1, envelopes: [envelope("m", 5, interrupted("early"))] }];
  const failed = Promise.withResolvers<unknown>();
  const delivery = new StreamDelivery({
    attach: async () => null,
    next: async (applied) => {
      asked.push(applied);
      return batches.shift() ?? Promise.withResolvers<StreamBatch | null>().promise;
    },
    yieldFrame: async () => {},
    sleep: async () => {},
  });
  // The store asked to open the stream; the shell's reply is delayed.
  const opening = router.open("m", { stream: "server" }, () => { throw new Error("store bug"); });
  await delivery.start(router.route, failed.resolve);
  // The batch has arrived but cannot be applied yet: nothing is acknowledged.
  await Promise.resolve(); await Promise.resolve();
  expect(asked).toEqual([0]);
  opened[0]!.reply.resolve(5);
  await opening;
  expect(String(await failed.promise)).toContain("store bug");
  // Still unacknowledged after the handler failed.
  expect(asked).toEqual([0]);
});
