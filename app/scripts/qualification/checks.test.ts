import { expect, test } from "bun:test";
import { nativeBackgroundChecks, nativeDictationStopSucceeded, nativeFailures, nativeFreshnessChecks, nativeHugeFixture, nativePhaseChecks, nativeProducerMode, nativeServerReadChecks, openingChecks, scheduleToolOutput, type NativePhaseWindow } from "./checks";
import { insideDirectory, linuxScratchEnvironment, macScratchSandbox, privateBusConfig } from "./native-isolation";

test("native Linux helpers never inherit desktop state or autoactivate services", () => {
  const env = linuxScratchEnvironment("/tmp/qualification");
  for (const key of ["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "TMPDIR", "NOLI_DATA_DIR", "NOLI_SERVER_DIR", "ALSA_CONFIG_PATH"]) {
    expect(env[key]).toStartWith("/tmp/qualification/");
  }
  expect(env.PATH).toBe("/usr/bin:/bin");
  expect(env.NOLI_SECRET_STORE).toBe("file");
  expect(env.PULSE_SERVER).toBe("unix:/tmp/qualification/no-audio.sock");
  const config = privateBusConfig('/tmp/scratch&"/dbus.sock');
  expect(config).toContain("scratch&amp;&quot;");
  expect(config).not.toMatch(/servicedir|standard_session_servicedirs|include/);
  expect(config).toContain("<auth>EXTERNAL</auth>");
});

test("native macOS sandbox denies real HOME rather than trusting HOME redirection", () => {
  expect(macScratchSandbox('/Users/example"name')).toContain('(deny file-read* file-write* (subpath "/Users/example\\\"name"))');
});

test("native macOS refuses a bundle the home sandbox would hide", () => {
  expect(insideDirectory("/Users/example/Noli.app", "/Users/example")).toBe(true);
  expect(insideDirectory("/Users/example", "/Users/example/")).toBe(true);
  expect(insideDirectory("/Users/example2/Noli.app", "/Users/example")).toBe(false);
  expect(insideDirectory("/private/tmp/Noli.app", "/Users/example")).toBe(false);
});

test("native qualification fails startup, idle, missing or partial sampling", () => {
  expect(nativeFailures({ sampling: { expected: 3, completed: 3 } })).toEqual([]);
  for (const report of [
    { error: "launch failed" },
    { startup: { error: "no visible window" }, sampling: { expected: 3, completed: 3 } },
    { idleError: "exited early", sampling: { expected: 3, completed: 3 } },
    { sampling: { expected: 3, completed: 2 } },
    {},
  ]) expect(nativeFailures(report).length).toBeGreaterThan(0);
});
test("native phase gates reject unavailable metrics, hidden parsing and queue regressions", () => {
  const good: NativePhaseWindow = { ordinary: true, inputSamples: 10, inputP95Ms: 15, draftChanged: true, frameSamples: 120, frameP95Ms: 16.7, frameGaps: [], longTasks: [], mainThread: { samples: 80, dispatchP95Ms: 1, dispatchMaxMs: 2, commandSamples: 20, commandMaxMs: 2, dropped: 0 }, markdown: { markdown: {} }, queue: { samples: 40, maxPendingBytes: 0, maxUnackedBytes: 0, maxOldestMs: 0 } };
  const options = { input: true, historical: true };
  expect(nativePhaseChecks(good, options).every(check => check.pass)).toBe(true);
  expect(nativePhaseChecks({ ...good, draftChanged: false }, options).every(check => check.pass)).toBe(false);
  expect(nativePhaseChecks({ ...good, longTasks: null }, options).every(check => check.pass)).toBe(true);
  for (const bad of [
    { ...good, longTasks: null, frameGaps: [60, 80] },
    { ...good, longTasks: null, frameGaps: [110] },
    { ...good, mainThread: { ...good.mainThread, samples: 0 } },
    { ...good, mainThread: { ...good.mainThread, dispatchMaxMs: 51 } },
    { ...good, mainThread: { ...good.mainThread, commandMaxMs: 51 } },
    { ...good, mainThread: { ...good.mainThread, dropped: 1 } },
    { ...good, longTasks: [60, 80] },
    { ...good, frameSamples: 0 },
    { ...good, inputSamples: 0 },
    { ...good, inputP95Ms: 100 },
    { ...good, frameP95Ms: 33 },
    { ...good, markdown: { markdown: { historical: 1 } } },
    { ...good, queue: { ...good.queue, maxPendingBytes: (4 << 20) + 1 } },
    { ...good, queue: { ...good.queue, maxUnackedBytes: (1 << 20) + 1 } },
    { ...good, queue: { ...good.queue, maxOldestMs: 501 } },
  ]) expect(nativePhaseChecks(bad, options).every(check => check.pass)).toBe(false);
  expect(nativePhaseChecks({ ...good, markdown: { markdown: { hidden: 1 } } }, { hidden: true }).every(check => check.pass)).toBe(false);
  // A one-off 4 MiB reply is one event, admitted alone above BATCH_BYTES; pending bytes stay gated.
  const oneOff = { ...good, ordinary: false, frameP95Ms: 1000, inputP95Ms: 1000, longTasks: null, queue: { ...good.queue, maxUnackedBytes: (4 << 20) + 540 } };
  expect(nativePhaseChecks(oneOff, options).every(check => check.pass)).toBe(true);
  expect(nativePhaseChecks({ ...oneOff, queue: { ...oneOff.queue, maxPendingBytes: (4 << 20) + 1 } }, options).every(check => check.pass)).toBe(false);
});

test("native producer-to-DOM ages reject missing, invalid and stale observations", () => {
  expect(nativeFreshnessChecks([12, 45, 500]).every(check => check.pass)).toBe(true);
  for (const ages of [[], [1], [10, 501], [-1, 10], [10, Number.NaN], [10, Number.POSITIVE_INFINITY]]) {
    expect(nativeFreshnessChecks(ages).every(check => check.pass)).toBe(false);
  }
});

test("native producer never returns undeclared tools during compaction", () => {
  expect(nativeProducerMode("QUALIFICATION-LOG", false, true)).toBe("log");
  expect(nativeProducerMode("QUALIFICATION-LOG", true, true)).toBe("short");
  for (const marker of ["QUALIFICATION-LOG", "QUALIFICATION-LARGE", "QUALIFICATION-STREAM", ""]) {
    expect(nativeProducerMode(marker, false, false)).toBe("summary");
  }
  expect(nativeProducerMode("QUALIFICATION-LARGE", false, true)).toBe("huge");
  expect(nativeProducerMode("QUALIFICATION-STREAM", false, true)).toBe("stream");
  expect(nativeProducerMode("QUALIFICATION-SHORT", false, true)).toBe("short");
});

test("native dictation completion accepts the real DictationText result only", () => {
  expect(nativeDictationStopSucceeded({ pending: false, text: { text: "The quick brown fox." } })).toBe(true);
  for (const result of [
    { pending: true, text: { text: "still recording" } },
    { pending: false, text: "not the native result shape" },
    { pending: false, text: { text: "  " } },
    { pending: false, text: null },
    { pending: false, error: "cancelled", text: { text: "stale" } },
  ]) expect(nativeDictationStopSucceeded(result)).toBe(false);
});

test("native background qualification rejects shared-checkout and unstarted producers", () => {
  const good = { distinctWorkspaces: 10, activeProducers: 9, streamRequests: 9 };
  expect(nativeBackgroundChecks(good).every(check => check.pass)).toBe(true);
  for (const bad of [{ ...good, distinctWorkspaces: 1 }, { ...good, activeProducers: 1 }, { ...good, streamRequests: 1 }]) {
    expect(nativeBackgroundChecks(bad).every(check => check.pass)).toBe(false);
  }
});

test("native huge payload is exactly four MiB without repeated model-loop content", () => {
  const payload = nativeHugeFixture();
  expect(payload.length).toBe(4 << 20);
  const blocks = payload.match(/.{64}/g)!;
  expect(new Set(blocks).size).toBe(blocks.length);
  expect(payload.slice(0, 64)).toBe(new Bun.CryptoHasher("sha256").update("noli-native-qualification-0").digest("hex"));
});


test("history opening independently enforces clicks, frames, long tasks and samples", () => {
  const good = { clickToFrameMs: [10], longTasks: [], frames: { count: 5, p95: 16.7, max: 16.7, over50ms: 0 } };
  expect(openingChecks([good]).every(check => check.pass)).toBe(true);
  for (const bad of [
    { ...good, clickToFrameMs: [150] },
    { ...good, frames: { ...good.frames, p95: 40 } },
    { ...good, longTasks: [80, 90] },
    { ...good, clickToFrameMs: [] },
    null,
  ]) expect(openingChecks([good, bad]).every(check => check.pass)).toBe(false);
});

test("tool workload emits every update and exact terminal bytes despite deadline delays", async () => {
  let clock = 0;
  const queued: { run: () => void; at: number }[] = [];
  const outputs: string[] = [];
  const completed = scheduleToolOutput(120, 256 << 10, 4000, output => { outputs.push(output); }, () => clock, (run, delay) => {
    queued.push({ run, at: clock + delay });
  });
  while (queued.length) {
    const next = queued.shift()!;
    clock = next.at + 100; // A delayed renderer callback on every update.
    next.run();
  }
  await completed;
  const line = "test result: ok. 412 passed; 0 failed; 3 ignored; finished in 2.31s\n";
  const expected = line.repeat(Math.ceil((256 << 10) / line.length)).slice(0, 256 << 10);
  expect(outputs).toHaveLength(120);
  expect(outputs.at(-1)).toBe(expected);
  expect(outputs.at(-1)!.length).toBe(256 << 10);
  expect(clock).toBeGreaterThan(4000);
});

test("native frame-gap timestamps are bounded without dropping budget samples", async () => {
  const source = await Bun.file(new URL("campaign.ts", import.meta.url)).text();
  const callback = source.match(/const frame=(now=>\{[^\n]+\});state\.frame=requestAnimationFrame\(frame\);/)?.[1];
  if (!callback) throw new Error("Missing production native frame sampler");
  const state = { stop: false, last: 0, frame: 0, frames: [] as number[], frameGapTimeline: [] as { atUnixMs: number; durationMs: number }[], frameGapTimelineDropped: 0 };
  const frame = new Function("state", "performance", "requestAnimationFrame", `const frame = ${callback}; return frame;`)(state, { timeOrigin: 1_000 }, () => 1) as (now: number) => void;
  frame(16);
  frame(66); // Exactly 50 ms is not over the gate.
  for (let index = 1; index <= 140; index++) frame(66 + index * 51);
  expect(state.frames).toHaveLength(142);
  expect(state.frames.filter(gap => gap > 50)).toHaveLength(140);
  expect(state.frameGapTimeline).toHaveLength(128);
  expect(state.frameGapTimeline[0]).toEqual({ atUnixMs: 1_117, durationMs: 51 });
  expect(state.frameGapTimelineDropped).toBe(12);
  state.stop = true;
  frame(100_000);
  expect(state.frames).toHaveLength(142);
});

test("native server reads retain the strict100ms gate and require valid in-page samples", () => {
  expect(nativeServerReadChecks([60, 99.9]).every(check => check.pass)).toBe(true);
  for (const samples of [[], [60], [60, 100], [60, 1215], [-1, 60], [60, Number.NaN], [60, Number.POSITIVE_INFINITY]]) {
    expect(nativeServerReadChecks(samples).every(check => check.pass)).toBe(false);
  }
});

test("native server-read timing excludes a slow external controller round trip", async () => {
  const source = await Bun.file(new URL("campaign.ts", import.meta.url)).text();
  const literal = source.match(/const invokeElapsedMs = await evaluate\(("(?:[^"\\]|\\.)*")\);/)?.[1];
  if (!literal) throw new Error("Missing production in-page server-read timing");
  const script = JSON.parse(literal) as string;
  let pageNow = 100;
  const measured = await new Function("window", "performance", `return (async () => {${script}})();`)({
    __TAURI_INTERNALS__: { invoke: async (operation: string, payload: unknown) => {
      expect(operation).toBe("client_call");
      expect(payload).toEqual({ machineId: "local", call: { command: { command: "server.info" }, expected: null } });
      pageNow += 60;
    } },
  }, { now: () => pageNow });
  const controllerRoundTripMs = 3495;
  expect(measured).toBe(60);
  expect(controllerRoundTripMs).toBeGreaterThan(100);
  expect(nativeServerReadChecks([measured, measured]).every(check => check.pass)).toBe(true);
});
