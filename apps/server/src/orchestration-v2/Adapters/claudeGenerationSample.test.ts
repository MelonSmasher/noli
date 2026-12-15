import { describe, expect, it } from "vite-plus/test";

import { type ClaudeGeneration, observeClaudeGeneration } from "./claudeGenerationSample.ts";

const ms = (value: number) => BigInt(value) * 1_000_000n;

/** Feeds one response's events in order, each at its time and with the usage seen so far. */
const run = (
  events: ReadonlyArray<readonly [type: string, atMs: number, outputTokens?: number]>,
) => {
  let generation: ClaudeGeneration | null = null;
  const samples = [];
  for (const [type, atMs, outputTokens] of events) {
    const event =
      type === "message_start"
        ? { type, message: { id: "msg-1", model: "claude-opus-5-5" } }
        : type === "server_tool_use"
          ? { type: "content_block_start", content_block: { type } }
          : { type };
    const observed = observeClaudeGeneration(generation, event, ms(atMs), outputTokens);
    generation = observed.generation;
    if (observed.sample !== null) samples.push(observed.sample);
  }
  return samples;
};

describe("observeClaudeGeneration", () => {
  it("times a response from its first content block to its end, with the message's output count", () => {
    expect(
      run([
        // The request waits and prefills for 3 s before any output.
        ["message_start", 0],
        ["content_block_start", 3_000],
        ["content_block_delta", 3_500],
        ["message_delta", 5_000, 120],
        ["message_stop", 5_000, 120],
      ]),
    ).toEqual([{ model: "claude-opus-5-5", outputTokens: 120, durationMs: 2_000 }]);
  });

  it("counts hidden thinking, which opens a block but streams no text", () => {
    expect(
      run([
        ["message_start", 0],
        ["content_block_start", 500],
        ["content_block_stop", 4_000],
        ["content_block_start", 4_000],
        ["message_stop", 4_500, 900],
      ]),
    ).toEqual([{ model: "claude-opus-5-5", outputTokens: 900, durationMs: 4_000 }]);
  });

  it("leaves the tool run between two responses out of both", () => {
    const samples = run([
      ["message_start", 0],
      ["content_block_start", 0],
      ["message_stop", 1_000, 50],
      // A 30 s tool call runs here.
      ["message_start", 31_000],
      ["content_block_start", 31_000],
      ["message_stop", 33_000, 100],
    ]);
    expect(samples.map((sample) => sample.durationMs)).toEqual([1_000, 2_000]);
  });

  it("publishes nothing for a response with no output block or no reported count", () => {
    expect(
      run([
        ["message_start", 0],
        ["message_stop", 1_000, 10],
        ["message_start", 2_000],
        ["content_block_start", 2_000],
        ["message_stop", 3_000],
      ]),
    ).toEqual([]);
    // Nor for one whose start names no model.
    const unnamed = observeClaudeGeneration(
      null,
      { type: "message_start", message: { id: "msg-2", model: "" } },
      ms(0),
      undefined,
    );
    expect(unnamed.generation).toBeNull();
  });

  it("does not measure a response in which a server tool ran", () => {
    expect(
      run([
        ["message_start", 0],
        ["content_block_start", 0],
        // A web search runs on the server for 20 s inside this one response.
        ["server_tool_use", 500],
        ["message_stop", 21_000, 200],
      ]),
    ).toEqual([]);
  });
});
