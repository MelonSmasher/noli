import { expect, test } from "bun:test";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gunzipSync } from "node:zlib";
import { allocationCommand } from "./native-allocation";
// A managed Bun launcher may select runtime mode for a compiled executable.
const bun = Bun.which("bun") ?? process.execPath;

test("allocation history is compressed and requires nonempty records", async () => {
  const dir = await mkdtemp(join(tmpdir(), "noli-allocation-test-"));
  try {
    const history = join(dir, "history.gz");
    const result = await allocationCommand([bun, "-e", 'console.log("18 calls for 52549088 bytes:\\n noli-app allocation stack")'], { history });
    expect(result.records).toBe(1);
    expect(gunzipSync(await readFile(history)).toString()).toContain("noli-app allocation stack");
    const empty = join(dir, "empty.gz");
    await expect(allocationCommand([bun, "-e", 'console.log("No allocation records")'], { history: empty })).rejects.toThrow("no nonempty allocation records");
    expect(existsSync(empty)).toBe(false);
  } finally { await rm(dir, { recursive: true, force: true }); }
});

test("oversized history fails and preserves preexisting artifacts", async () => {
  const dir = await mkdtemp(join(tmpdir(), "noli-allocation-test-"));
  try {
    const history = join(dir, "history.gz");
    await expect(allocationCommand([bun, "-e", 'console.log("x".repeat(4096))'], { history, maxBytes: 1024 })).rejects.toThrow("exceeded 1024");
    expect(existsSync(history)).toBe(false);
    await writeFile(history, "prior evidence");
    await expect(allocationCommand([bun, "-e", 'console.log("new")'], { history })).rejects.toThrow();
    expect(await readFile(history, "utf8")).toBe("prior evidence");
  } finally { await rm(dir, { recursive: true, force: true }); }
});

(process.platform === "win32" ? test.skip : test)("timeout terminates descendants holding inherited diagnostic pipes", async () => {
  await expect(allocationCommand([bun, "-e", 'const {spawn}=require("node:child_process");spawn(process.execPath,["-e","setTimeout(()=>{},60000)"],{stdio:"inherit"});'], { timeoutMs: 500 })).rejects.toThrow("exceeded 500 ms");
  // This is an OS process-group/pipe integration boundary: fake timers cannot
  // exercise whether real descendants release inherited descriptors.
}, 5000);
