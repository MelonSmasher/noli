import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compileModule } from "svelte/compiler";
import { flushSync, untrack } from "svelte";

const source = await readFile(new URL("deviceIcons.svelte.ts", import.meta.url), "utf8");
const wrapper = `export function create(localStorage, window, untrack) {
  ${source.replace(/^import .*;\n/gm, "").replace("export const deviceIcons = new DeviceIcons();", "const model = $state({ ready: true, snapshot: { revision: '1', entries: [], sync: { group_id: null }, machine_icon_sync: { group_id: 'gateway.paired.v1' } }, machines: [], infos: {} }); return { icons: new DeviceIcons(), model, iconSyncState };").replace(/^export /gm, "")}
}`;
const javascript = new Bun.Transpiler({ loader: "ts" }).transformSync(wrapper);
const runtime = new URL("../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
const compiled = compileModule(javascript, { filename: "device-icons-test.svelte.js", generate: "client", dev: false }).js.code;
// The generated rune module is runtime-selected; static import cannot load it.
const { create } = await import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(runtime))).toString("base64")}`);
const key = "noli.device-icons";
const settle = async () => { for (let i = 0; i < 15; i++) { await Promise.resolve(); flushSync(); } };

function fixture(saved: Record<string, string> = {}, storage = new Map([[key, JSON.stringify(saved)]])) {
  let storageWrites = 0;
  const listeners = new Map();
  const { icons, model } = create({
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => { storageWrites++; storage.set(key, value); },
    removeItem: (key: string) => { storageWrites++; storage.delete(key); },
  }, { addEventListener: (name: string, fn: unknown) => listeners.set(name, fn), removeEventListener: (name: string) => listeners.delete(name) }, untrack);
  const machine = { id: "local", transport: { kind: "local" } };
  const info = { server_id: "melifera-server", os: "linux" };
  model.machines = [{ machine }];
  model.infos.local = info;
  const writes: { scope: string; edits: unknown[] }[] = [];
  let unavailable = 0;
  const host = {
    snapshot: () => model.snapshot,
    ready: () => model.ready,
    machines: () => model.machines,
    info: (id: string) => model.infos[id],
    save: async (scope: string, edits: { key: { field: string; machine: string }; change: { mode: string; value?: { field: string; value: string | null } } }[]) => {
      writes.push({ scope, edits });
      for (const edit of edits) {
        const entries = model.snapshot.entries;
        let entry = entries.find((entry: { key: { machine: string } }) => entry.key.machine === edit.key.machine);
        if (!entry) { entry = { key: edit.key, fleet: null, local: null }; entries.push(entry); }
        entry[scope === "fleet" ? "fleet" : "local"] = edit.change.mode === "inherit" ? null : edit.change;
        const desired = entry.local ?? entry.fleet;
        entry.effective = desired?.mode === "set" ? desired.value : { field: "machine_icon", value: null };
      }
      model.snapshot.revision = String(Number(model.snapshot.revision) + 1);
      return true;
    },
    unavailable: () => { unavailable++; },
  };
  return { icons, model, host, writes, storage, machine, info, storageWrites: () => storageWrites, unavailable: () => unavailable };
}

const entry = (value: string | null) => ({ key: { field: "machine_icon", machine: "melifera-server" }, effective: { field: "machine_icon", value }, local: null, fleet: { mode: "set", value: { field: "machine_icon", value } }, conflict: false });

test("shared machine identity beats client-local IDs and shared Automatic beats legacy selections", async () => {
  const f = fixture({ local: "laptop", unknown: "cloud" });
  f.model.snapshot.entries = [entry(null)];
  const stop = f.icons.init(f.host);
  await settle();
  expect(f.icons.icon(f.machine, f.info)).toBe("linux");
  expect(f.writes).toEqual([]);
  expect(JSON.parse(f.storage.get(key)!)).toEqual({ unknown: "cloud" });
  f.model.snapshot.entries = [entry("laptop")];
  expect(f.icons.icon({ id: "mesh-melifera", transport: { kind: "mesh" } }, f.info)).toBe("laptop");
  f.model.snapshot.entries = [entry(null)];
  expect(f.icons.icon({ id: "mesh-melifera", transport: { kind: "mesh" } }, f.info)).toBe("linux");
  stop();
});

test("legacy icon waits for server identity then imports once; standalone choices promote once paired", async () => {
  const f = fixture({ local: "laptop" });
  f.model.snapshot.machine_icon_sync.group_id = null;
  delete f.model.infos.local;
  const stop = f.icons.init(f.host);
  await settle();
  expect(f.writes).toEqual([]);
  expect(f.storage.has(key)).toBe(true);
  f.model.infos.local = f.info;
  await settle();
  expect(f.icons.icon(f.machine, f.info)).toBe("laptop");
  expect(f.writes.map(write => write.scope)).toEqual(["this_machine"]);
  expect(f.storage.has(key)).toBe(false);
  f.model.snapshot.machine_icon_sync.group_id = "gateway.paired.v1";
  await settle();
  expect(f.writes.map(write => write.scope)).toEqual(["this_machine", "fleet", "this_machine"]);
  expect(f.model.snapshot.entries[0].local).toBe(null);
  expect(f.model.snapshot.entries[0].fleet.value.value).toBe("laptop");
  const count = f.writes.length;
  await settle();
  expect(f.writes.length).toBe(count);
  stop();
});

test("queued icon changes stay optimistic and a failed earlier save cannot undo a newer choice", async () => {
  const f = fixture();
  f.model.snapshot.entries = [entry("cloud")];
  const gates = [Promise.withResolvers<boolean>(), Promise.withResolvers<boolean>()];
  let calls = 0;
  f.host.save = async () => gates[calls++]!.promise;
  const stop = f.icons.init(f.host);
  await settle();
  const first = f.icons.set("local", "laptop");
  expect(f.icons.icon(f.machine, f.info)).toBe("laptop");
  await settle();
  const second = f.icons.set("local", "star");
  gates[0]!.resolve(false);
  expect(await first).toBe(false);
  expect(f.icons.icon(f.machine, f.info)).toBe("star");
  gates[1]!.resolve(false);
  expect(await second).toBe(false);
  expect(f.icons.icon(f.machine, f.info)).toBe("cloud");
  f.model.ready = false;
  expect(await f.icons.set("local", "shield")).toBe(false);
  expect(f.unavailable()).toBe(1);
  expect(f.icons.icon(f.machine, f.info)).toBe("cloud");
  stop();
});

test("offline restart keeps shared choices and Automatic; live replacement identity wins without idle cache writes", async () => {
  const first = fixture();
  first.model.snapshot.entries = [entry("cloud")];
  const stopFirst = first.icons.init(first.host);
  await settle();
  stopFirst();

  const restarted = fixture({}, first.storage);
  delete restarted.model.infos.local;
  restarted.model.snapshot.entries = [entry("cloud")];
  const stop = restarted.icons.init(restarted.host);
  await settle();
  expect(restarted.icons.icon(restarted.machine, null)).toBe("cloud");
  restarted.model.snapshot.entries = [entry(null)];
  expect(restarted.icons.icon(restarted.machine, null)).toBe("linux");
  const writes = restarted.storageWrites();
  restarted.model.snapshot.revision = "10";
  await settle();
  expect(restarted.storageWrites()).toBe(writes);
  expect(restarted.writes).toEqual([]);

  restarted.model.snapshot.entries = [entry("cloud")];
  restarted.model.infos.local = { server_id: "replacement-server", os: "windows" };
  expect(restarted.icons.icon(restarted.machine, restarted.model.infos.local)).toBe("windows");
  await settle();
  expect(await restarted.icons.set("local", "star")).toBe(true);
  delete restarted.model.infos.local;
  expect(restarted.icons.icon(restarted.machine, null)).toBe("star");
  expect(restarted.model.snapshot.entries.find((row: { key: { machine: string } }) => row.key.machine === "melifera-server").effective.value).toBe("cloud");
  stop();
});

test("icon sync names unpaired, unapproved, outdated and failed peers instead of hiding them", () => {
  const { iconSyncState } = create({ getItem: () => null, setItem() {}, removeItem() {} }, { addEventListener() {}, removeEventListener() {} }, untrack);
  const local = { id: "local", label: "bombus", transport: { kind: "local" } };
  const peer = (instance_id: string) => ({ id: `mesh-${instance_id}`, label: instance_id, transport: { kind: "mesh", instance_id } });
  const snapshot = (group_id: string | null, peers: unknown[] = []) => ({ revision: "1", entries: [], sync: { group_id: null, peers: [], conflicts: [] }, machine_icon_sync: { group_id, peers, conflicts: [] }, pending: false });
  const state = (instance_id: string, status: string, authorized = true, error: string | null = null) => ({ instance_id, name: instance_id, authorized, status, error });
  expect(iconSyncState(snapshot(null), local)).toMatchObject({ problem: true });
  expect(iconSyncState(snapshot(null), peer("apis"))).toBeNull();
  const paired = snapshot("gateway.paired.v1", [state("synced", "applied"), state("waiting", "pending"), state("old", "unsupported"), state("broken", "error", true, "Peer refused"), state("revoked", "revoked", false)]);
  expect(iconSyncState(paired, local)).toBeNull();
  expect(iconSyncState(paired, peer("synced"))).toEqual({ text: "In sync", problem: false });
  expect(iconSyncState(paired, peer("waiting"))).toEqual({ text: "Waiting to sync", problem: false });
  expect(iconSyncState(paired, peer("old"))!.text).toContain("update Noli on old");
  expect(iconSyncState(paired, peer("broken"))).toEqual({ text: "Not shared: Peer refused", problem: true });
  for (const id of ["revoked", "unknown"]) expect(iconSyncState(paired, peer(id))).toMatchObject({ problem: true });
  // Older servers omit the field: never claim a pairing state they did not report.
  expect(iconSyncState({ revision: "1", entries: [], sync: { group_id: "fleet", peers: [], conflicts: [] }, pending: false }, local)).toMatchObject({ problem: true });
});
