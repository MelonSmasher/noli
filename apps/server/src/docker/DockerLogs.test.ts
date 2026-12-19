import { describe, expect, it } from "@effect/vitest";

import { demuxDockerLogFrames, keepDockerLogTail } from "./DockerLogs.ts";

const frame = (stream: number, text: string) => {
  const payload = Buffer.from(text, "utf8");
  const header = Buffer.alloc(8);
  header[0] = stream;
  header.writeUInt32BE(payload.length, 4);
  return Buffer.concat([header, payload]);
};

describe("Docker logs", () => {
  it("joins frames that arrive cut across reads", () => {
    const bytes = Buffer.concat([frame(1, "out line\n"), frame(2, "err line\n")]);
    const decoder = new TextDecoder();
    let pending: Uint8Array = new Uint8Array(0);
    let text = "";
    // Every split point, including inside a header and inside a payload.
    for (let at = 0; at < bytes.length; at += 3) {
      const next = demuxDockerLogFrames(pending, bytes.subarray(at, at + 3));
      pending = next.pending;
      for (const payload of next.payloads) text += decoder.decode(payload, { stream: true });
    }
    expect(text).toBe("out line\nerr line\n");
    expect(pending.length).toBe(0);
  });

  it("keeps the newest lines within the byte cap", () => {
    const text = Array.from({ length: 100 }, (_, index) => `line ${index}`).join("\n");
    const kept = keepDockerLogTail(text, 40);
    expect(kept.truncated).toBe(true);
    expect(kept.text.endsWith("line 99")).toBe(true);
    expect(kept.text.startsWith("line ")).toBe(true);
    expect(Buffer.byteLength(kept.text)).toBeLessThanOrEqual(40);
    expect(keepDockerLogTail("short", 40)).toEqual({ text: "short", truncated: false });
  });
});
