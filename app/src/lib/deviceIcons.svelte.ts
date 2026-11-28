import type { Machine, MachineView, PreferenceEdit, PreferenceScope, PreferencesSnapshot, ServerInfo } from "@melonsmasher/noli-contracts";
import { untrack } from "svelte";

// Remote is deliberately not a device identity option.
export const DEVICE_ICONS = [
  { name: "apple", label: "Apple" }, { name: "windows", label: "Windows" },
  { name: "linux", label: "Tux" }, { name: "laptop", label: "Laptop" },
  { name: "server", label: "Server" }, { name: "cloud", label: "Cloud" },
  { name: "star", label: "Star" }, { name: "shield", label: "Shield" },
  { name: "folder", label: "Folder" }, { name: "layers", label: "Layers" },
] as const;
export type DeviceIcon = typeof DEVICE_ICONS[number]["name"];
const KEY = "noli.device-icons";
const IDENTITIES_KEY = "noli.machine-identities";
type MachineIdentity = Pick<ServerInfo, "server_id" | "os">;
function parseIdentities(text: string | null): Record<string, MachineIdentity> {
  try {
    const value = JSON.parse(text ?? "{}");
    if (!value || typeof value !== "object" || Array.isArray(value)) return {};
    return Object.fromEntries(Object.entries(value).filter(([, info]) => {
      const identity = info as Partial<MachineIdentity> | null;
      return identity && typeof identity.server_id === "string" && /^[A-Za-z0-9_.-]{1,256}$/.test(identity.server_id)
        && typeof identity.os === "string" && identity.os.length <= 64;
    })) as Record<string, MachineIdentity>;
  } catch { return {}; }
}
function parse(text: string | null): Record<string, DeviceIcon> {
  try {
    const value = JSON.parse(text ?? "{}");
    if (!value || typeof value !== "object" || Array.isArray(value)) return {};
    return Object.fromEntries(Object.entries(value).filter(([, icon]) => DEVICE_ICONS.some(i => i.name === icon))) as Record<string, DeviceIcon>;
  } catch { return {}; }
}
export function defaultDeviceIcon(os: string): DeviceIcon {
  switch (os.toLowerCase()) {
    case "macos": case "darwin": return "apple";
    case "windows": case "win32": return "windows";
    case "linux": return "linux";
    default: return "laptop";
  }
}
/** Fleet icons ride Mesh pairing, not the opt-in settings-sync group. */
function shared(snapshot: PreferencesSnapshot | undefined): boolean {
  return !!snapshot?.machine_icon_sync?.group_id;
}

/**
 * Whether this device's icon choices reach `machine`, from this device's
 * preferences. `problem` marks states where choices are not being shared.
 */
export function iconSyncState(snapshot: PreferencesSnapshot | undefined, machine: Machine): { text: string; problem: boolean } | null {
  if (!snapshot) return null;
  if (!shared(snapshot)) {
    return machine.transport.kind === "local" ? { text: "Not shared: pair this machine in Settings → Mesh to share icon choices.", problem: true } : null;
  }
  if (machine.transport.kind !== "mesh") return null;
  const instance = machine.transport.instance_id;
  const peer = snapshot.machine_icon_sync?.peers.find(peer => peer.instance_id === instance);
  if (!peer?.authorized) return { text: `Not shared: ${machine.label} doesn't replicate with this machine. Allow it in Settings → Mesh.`, problem: true };
  switch (peer.status) {
    case "applied": return { text: "In sync", problem: false };
    case "unsupported": return { text: `Not shared: update Noli on ${machine.label} to receive icon choices.`, problem: true };
    case "error": return { text: `Not shared: ${peer.error ?? "the last exchange failed"}`, problem: true };
    default: return { text: "Waiting to sync", problem: false };
  }
}
interface IconHost {
  snapshot(): PreferencesSnapshot | undefined;
  ready(): boolean;
  machines(): MachineView[];
  info(id: string): ServerInfo | null | undefined;
  save(scope: PreferenceScope, edits: PreferenceEdit[]): Promise<boolean>;
  unavailable(): void;
}

export class DeviceIcons {
  #legacy = $state<Record<string, DeviceIcon>>({});
  #identities = $state<Record<string, MachineIdentity>>({});
  #pending = $state<Record<string, { icon: DeviceIcon | null; token: number }>>({});
  #host = $state.raw<IconHost | null>(null);
  #writes: Promise<unknown> = Promise.resolve();
  #migration = "";
  #token = 0;
  #icons = $derived.by(() => {
    const icons = new Map<string, DeviceIcon | null>();
    for (const entry of this.#host?.snapshot()?.entries ?? []) {
      if (entry.key.field === "machine_icon" && entry.effective.field === "machine_icon") icons.set(entry.key.machine, entry.effective.value);
    }
    return icons;
  });

  init(host: IconHost): () => void {
    this.#host = host;
    this.#migration = "";
    try { this.#legacy = parse(localStorage.getItem(KEY)); } catch { /* Import when storage is available. */ }
    try { this.#identities = parseIdentities(localStorage.getItem(IDENTITIES_KEY)); } catch { this.#identities = {}; }
    const sync = (event: StorageEvent) => {
      if (event.key === KEY || event.key === null) this.#legacy = parse(event.newValue);
      if (event.key === IDENTITIES_KEY || event.key === null) this.#identities = parseIdentities(event.newValue);
    };
    window.addEventListener("storage", sync);
    const stop = $effect.root(() => {
      $effect(() => {
        const ready = host.ready(), snapshot = host.snapshot();
        const machines = host.machines().map(({ machine }) => {
          const info = host.info(machine.id);
          return { id: machine.id, server: info?.server_id, os: info?.os };
        });
        const legacy = this.#legacy;
        if (!ready || !snapshot) return;
        untrack(() => this.#remember(machines));
        // One attempt per observed revision/input. Failures stay visible, never spin at rest.
        const stamp = JSON.stringify([snapshot.revision, shared(snapshot), machines, legacy]);
        untrack(() => {
          if (this.#migration === stamp) return;
          this.#migration = stamp;
          void this.#enqueue(() => this.#migrate(host, machines));
        });
      });
    });
    return () => { stop(); window.removeEventListener("storage", sync); this.#host = null; this.#pending = {}; };
  }

  #remember(machines: { id: string; server: string | undefined; os: string | undefined }[]): void {
    // Cache identity facts, never icon choices. Live ServerInfo always wins.
    const next = Object.fromEntries(machines.flatMap(({ id, server, os }) => {
      const info = server ? { server_id: server, os: os ?? "" } : this.#identities[id];
      return info ? [[id, info]] : [];
    }));
    const ids = Object.keys(next);
    if (ids.length === Object.keys(this.#identities).length && ids.every(id => {
      const info = next[id]!, previous = this.#identities[id];
      return info.server_id === previous?.server_id && info.os === previous?.os;
    })) return;
    this.#identities = next;
    try { localStorage.setItem(IDENTITIES_KEY, JSON.stringify(next)); } catch { /* Offline identity caching is best effort. */ }
  }

  #enqueue<T>(work: () => Promise<T>): Promise<T> {
    const result = this.#writes.then(work);
    this.#writes = result.catch(() => {});
    return result;
  }

  #forget(ids: string[]): void {
    const next = { ...this.#legacy };
    for (const id of ids) delete next[id];
    this.#legacy = next;
    try {
      if (Object.keys(next).length) localStorage.setItem(KEY, JSON.stringify(next));
      else localStorage.removeItem(KEY);
    } catch { /* The durable server choice is already authoritative. */ }
  }

  async #migrate(host: IconHost, machines: { id: string; server: string | undefined }[]): Promise<void> {
    if (this.#host !== host || !host.ready()) return;
    let snapshot = host.snapshot();
    if (!snapshot) return;
    const fleet = shared(snapshot);
    const edits: PreferenceEdit[] = [], forgotten: string[] = [];
    for (const { id, server } of machines) {
      const icon = this.#legacy[id];
      if (!server || !icon) continue;
      const entry = snapshot.entries.find(entry => entry.key.field === "machine_icon" && entry.key.machine === server);
      // A shared Automatic or conflict is a real choice, never a missing override.
      if (!entry) edits.push({ key: { field: "machine_icon", machine: server }, change: { mode: "set", value: { field: "machine_icon", value: icon } } });
      forgotten.push(id);
    }
    if (edits.length && !await host.save(fleet ? "fleet" : "this_machine", edits)) return;
    if (this.#host !== host) return;
    if (forgotten.length) this.#forget(forgotten);
    snapshot = host.snapshot();
    if (!fleet || !snapshot) return;
    const local = snapshot.entries.filter(entry => entry.key.field === "machine_icon" && entry.local);
    const promote: PreferenceEdit[] = local.filter(entry => !entry.fleet && !entry.conflict).map(entry => ({ key: entry.key, change: entry.local! }));
    if (promote.length && !await host.save("fleet", promote)) return;
    if (local.length) await host.save("this_machine", local.map(entry => ({ key: entry.key, change: { mode: "inherit" } })));
  }

  set(id: string, icon: DeviceIcon | null): Promise<boolean> {
    const host = this.#host, machine = host?.info(id)?.server_id ?? this.#identities[id]?.server_id;
    if (!host || !machine || !host.ready()) { host?.unavailable(); return Promise.resolve(false); }
    const token = ++this.#token;
    this.#pending[machine] = { icon, token };
    return this.#enqueue(async () => {
      try {
        if (this.#host !== host) return false;
        const saved = await host.save(shared(host.snapshot()) ? "fleet" : "this_machine", [{
          key: { field: "machine_icon", machine },
          change: { mode: "set", value: { field: "machine_icon", value: icon } },
        }]);
        if (saved && this.#legacy[id]) this.#forget([id]);
        return saved;
      } finally {
        if (this.#pending[machine]?.token === token) delete this.#pending[machine];
      }
    });
  }

  icon(machine: Machine, info: ServerInfo | null | undefined): DeviceIcon {
    const localOS = typeof navigator === "undefined" ? "" : navigator.platform;
    const cached = this.#identities[machine.id];
    const os = info?.os ?? cached?.os ?? (machine.transport.kind === "local" ? (/Mac/i.test(localOS) ? "macos" : /Win/i.test(localOS) ? "windows" : /Linux/i.test(localOS) ? "linux" : "") : "");
    const identity = info?.server_id ?? cached?.server_id;
    const pending = identity ? this.#pending[identity] : undefined;
    if (pending) return pending.icon ?? defaultDeviceIcon(os);
    if (identity && this.#icons.has(identity)) return this.#icons.get(identity) ?? defaultDeviceIcon(os);
    return this.#legacy[machine.id] ?? defaultDeviceIcon(os);
  }
}
export const deviceIcons = new DeviceIcons();
