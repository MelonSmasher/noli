import { spawn } from "node:child_process";
import { createWriteStream, openSync, statSync } from "node:fs";
import { rm } from "node:fs/promises";
import { Transform } from "node:stream";
import { pipeline } from "node:stream/promises";
import { createGzip } from "node:zlib";

// Profiles are finite artifacts, not logs: bound both interpreter input and
// graph size, and retain only a 4 KiB diagnostic tail per output stream.
export const ALLOCATION_MAX_BYTES = 512 * 1024 * 1024;
const TAIL_BYTES = 4096;
export async function allocationCommand(command: string[], options: { history?: string; graph?: string; timeoutMs?: number; maxBytes?: number } = {}) {
  const limit = options.maxBytes ?? ALLOCATION_MAX_BYTES;
  // Reserve before starting the utility; failed exclusivity must never remove
  // an artifact owned by an earlier run.
  const historyFile = options.history ? createWriteStream(options.history, { fd: openSync(options.history, "wx"), autoClose: true }) : null;
  const child = spawn(command[0]!, command.slice(1), { detached: true, stdio: ["ignore", "pipe", "pipe"], env: { PATH: "/usr/bin:/bin", LC_ALL: "C" } });
  let failure: Error | null = null;
  let stdoutTail = Buffer.alloc(0), stderrTail = Buffer.alloc(0), plainBytes = 0, records = 0, pending = "";
  const tail = (previous: Buffer, chunk: Buffer) => Buffer.concat([previous, chunk.subarray(Math.max(0, chunk.length - TAIL_BYTES))]).subarray(-TAIL_BYTES);
  const stop = (error: Error) => {
    failure ??= error;
    // A detached process group owns any utility descendants. Destroy readers as
    // well: descendants holding inherited pipes must not delay timeout handling.
    if (child.pid) { try { process.kill(-child.pid, "SIGKILL"); } catch {} }
    child.stdout.destroy(error);
    child.stderr.destroy();
  };
  child.stdout.on("error", () => {});
  child.stderr.on("error", () => {});
  child.stderr.on("data", (chunk: Buffer) => { stderrTail = tail(stderrTail, chunk); });
  const exited = Promise.withResolvers<number | null>();
  child.once("error", exited.reject);
  child.once("exit", (code) => exited.resolve(code));
  const deadline = setTimeout(() => stop(new Error(`Allocation command exceeded ${options.timeoutMs ?? 120_000} ms`)), options.timeoutMs ?? 120_000);
  const graphTimer = options.graph ? setInterval(() => {
    try { if (statSync(options.graph!).size > limit) stop(new Error(`Allocation memgraph exceeded ${limit} bytes`)); }
    catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") stop(error as Error); }
  }, 250) : undefined;
  const inspect = new Transform({ transform(chunk: Buffer, _encoding, callback) {
    plainBytes += chunk.length;
    stdoutTail = tail(stdoutTail, chunk);
    if (plainBytes > limit) { const error = new Error(`Allocation output exceeded ${limit} uncompressed bytes`); stop(error); callback(error); return; }
    if (options.history) {
      // Count complete malloc_history allocation records without accumulating
      // arbitrary stack lines (which can themselves be very long).
      const text = pending + chunk.toString("utf8");
      const lines = text.split("\n");
      pending = lines.pop()!.slice(-256);
      for (const line of lines) if (/^\s*[1-9]\d* calls? for [1-9]\d* bytes:/.test(line)) records++;
    }
    callback(null, options.history ? chunk : undefined);
  } });
  const output = historyFile
    ? pipeline(child.stdout, inspect, createGzip(), historyFile)
    : pipeline(child.stdout, inspect);
  // Observe failures immediately, while still waiting for process exit.
  const drained = output.catch((error: Error) => { stop(error); });
  const errorsDrained = Promise.withResolvers<void>();
  child.stderr.once("end", () => errorsDrained.resolve());
  child.stderr.once("close", () => errorsDrained.resolve());
  try {
    const exitCode = await exited.promise;
    await Promise.all([drained, errorsDrained.promise]);
    if (failure) throw failure;
    if (options.history && /^\s*[1-9]\d* calls? for [1-9]\d* bytes:/.test(pending)) records++;
    const diagnostic = `${stdoutTail.toString("utf8")}\n${stderrTail.toString("utf8")}`;
    if (exitCode !== 0) throw new Error(`Allocation command failed (${exitCode}): ${diagnostic}`);
    if (options.history && records === 0) throw new Error(`Allocation history contains no nonempty allocation records: ${diagnostic}`);
    if (options.graph && (statSync(options.graph).size === 0 || statSync(options.graph).size > limit)) throw new Error(`Allocation memgraph must contain 1..${limit} bytes`);
    return { exitCode, plainBytes, records, diagnostic };
  } finally {
    clearTimeout(deadline);
    clearInterval(graphTimer);
    if (child.exitCode === null && child.signalCode === null) stop(new Error("Allocation command stopped"));
    await drained;
    if (options.history && (failure || child.exitCode !== 0 || records === 0)) await rm(options.history, { force: true });
    if (options.graph) {
      try { if (statSync(options.graph).size > limit) await rm(options.graph, { force: true }); }
      catch (error) { if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error; }
    }
  }
}
