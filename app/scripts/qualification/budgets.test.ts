// The budgets file is the published contract for qualification reports. Its
// delivery limits must be the limits the native shell actually enforces, and
// its responsiveness budgets the proposed issue #45 values; drift in either
// direction makes reports judge against fiction.
import { expect, test } from "bun:test";
import { join } from "node:path";
import budgets from "./budgets.json";

const root = join(import.meta.dir, "../../..");

/** Evaluates a `pub const NAME: usize = <shift expression>;` from Rust source. */
async function rustConst(file: string, name: string): Promise<number> {
  const source = await Bun.file(join(root, file)).text();
  const match = source.match(new RegExp(`pub const ${name}: usize = (\\d+) << (\\d+);`));
  if (!match) throw new Error(`${name} not found in ${file}`);
  return Number(match[1]) * 2 ** Number(match[2]);
}

test("delivery budgets equal the native outbox limits", async () => {
  expect(budgets.delivery.pendingBytes).toBe(await rustConst("crates/noli-client/src/delivery.rs", "PENDING_BYTES"));
  expect(budgets.delivery.batchBytes).toBe(await rustConst("crates/noli-client/src/delivery.rs", "BATCH_BYTES"));
});

test("responsiveness budgets are the proposed ordinary-workload values", () => {
  expect(budgets.inputToPaintP95Ms).toBe(100);
  expect(budgets.frameIntervalP95Ms).toBe(33);
  expect(budgets.longTaskMs).toBe(50);
  expect(budgets.maxLongTasksOverBudget).toBe(1);
  expect(budgets.historicalMarkdownRenders).toBe(0);
  expect(budgets.hiddenMarkdownRenders).toBe(0);
});

test("child budgets reject eager hydration, progress work and unbounded rereads", () => {
  expect(budgets.children).toEqual({ openOutputCalls: 2, openOutputBytes: 1 << 20, progressMetadataWrites: 0, progressHistoryProjects: 0, hiddenOutputCalls: 0, historyQuietMs: 5000, metadataQuietMs: 5000, selectedBytesPerEvent: 192 << 10 });
});
