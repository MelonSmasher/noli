// Allowed: ES2023, the declared runtime globals, declared dependencies and type-only optional peers.
import type { Token } from "marked";
import type { Terminal } from "@xterm/xterm";
import { helper } from "./helper";

export type Host = { setTimeout(run: () => void, ms: number): unknown; now(): number };

export async function load(host: Host, url: string, terminal?: Terminal): Promise<string> {
  const parsed = new URL(url);
  const controller = new AbortController();
  await new Promise<void>(done => host.setTimeout(done, 1));
  console.log(parsed.hostname, controller.signal.aborted, terminal?.rows, host.now());
  const tokens: Token[] = [];
  return helper(new TextDecoder().decode(new TextEncoder().encode(url))) + tokens.length;
}
