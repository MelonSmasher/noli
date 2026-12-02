import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import type { FleetReplicaView, MeshControllerView, MeshStatus, PairingHintCode } from "@melonsmasher/noli-contracts";

const module = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const unavailable = "() => { throw new Error('Native calls and polling are unavailable during SSR'); }";
const stubs: Record<string, string> = {
  "svelte": import.meta.resolve("svelte"),
  "svelte/internal/server": import.meta.resolve("svelte/internal/server"),
  "@melonsmasher/noli-presentation/pairing": import.meta.resolve("@melonsmasher/noli-presentation/pairing"),
  "$lib/surface": module(`export const pollWhileVisible = ${unavailable};`),
  "$lib/api": module(`export const clientCall = ${unavailable}, meshPairingHint = ${unavailable}, meshRequest = ${unavailable}, meshStatus = ${unavailable}, openLink = ${unavailable};`),
  "$lib/mesh": new URL("../../mesh.ts", import.meta.url).href,
  "$lib/mesh-devices": new URL("../../mesh-devices.ts", import.meta.url).href,
  "$lib/mesh-replicas": new URL("../../mesh-replicas.ts", import.meta.url).href,
  "$lib/format": new URL("../../format.ts", import.meta.url).href,
  "$lib/settings-search": module(`export const revealSettingsTarget = ${unavailable};`),
  "$lib/sources": module(`export const machineIcon = () => "apple";`),
  "$lib/store.svelte": module(`export const THIS_DEVICE = "this-device"; export const store = { machines: [], servers: {}, machine: () => undefined };`),
};

/** Server-compiles a component, compiling the settings primitives it imports the same way. */
async function serverComponent(file: URL, source?: string): Promise<string> {
  const code = compile(source ?? await readFile(file, "utf8"), { filename: file.pathname, generate: "server", dev: false }).js.code;
  const imports = new Map<string, string>();
  for (const [, specifier] of code.matchAll(/\bfrom\s*["']([^"']+)["']/g)) {
    if (imports.has(specifier!)) continue;
    if (stubs[specifier!]) imports.set(specifier!, stubs[specifier!]!);
    else if (specifier!.startsWith(".") && specifier!.endsWith(".svelte")) imports.set(specifier!, await serverComponent(new URL(specifier!, file)));
    else throw new Error(`Unresolved import in ${file.pathname}: ${specifier}`);
  }
  return module(code.replace(/\bfrom\s*(["'])([^"']+)\1/g, (_match, _quote: string, specifier: string) => `from ${JSON.stringify(imports.get(specifier))}`));
}
stubs["../Icon.svelte"] = await serverComponent(new URL("IconStub.svelte", import.meta.url), `<script lang="ts">let { name } = $props();</script><i data-icon={name}></i>`);
stubs["./MixedSetting.svelte"] = await serverComponent(new URL("MixedSettingStub.svelte", import.meta.url), "");

/** The production markup, seeded with what its mounted polls would load. */
async function meshSettings() {
  const file = new URL("MeshSettings.svelte", import.meta.url);
  let source = await readFile(file, "utf8");
  const seeds: [string, string][] = [
    ["let status = $state<MeshStatus | null>(null);", "let { snapshot: status, views = null, replicaViews = null, hintCode = null } = $props<{ snapshot: MeshStatus; views?: MeshControllerView[] | null; replicaViews?: FleetReplicaView[] | null; hintCode?: PairingHintCode | null }>();\n  const document = { hidden: true };"],
    ["let controllerViews = $state<MeshControllerView[] | null>(null);", "let controllerViews = $derived(views);"],
    ["let replicas = $state<FleetReplicaView[] | null>(null);", "let replicas = $derived(replicaViews);"],
    ["let hint = $state<PairingHintCode | null>(null);", "let hint = $derived(hintCode);"],
  ];
  for (const [from, to] of seeds) {
    if (!source.includes(from)) throw new Error(`Missing MeshSettings initializer: ${from}`);
    source = source.replace(from, to);
  }
  // The compiled production component is a runtime data: URL; no static import can name it.
  const component = (await import(await serverComponent(file, source))).default;
  return (snapshot: MeshStatus, views: MeshControllerView[] | null = null, replicaViews: FleetReplicaView[] | null = null, hintCode: PairingHintCode | null = null) =>
    render(component, { props: { snapshot, views, replicaViews, hintCode } }).body.replace(/<!--[^>]*-->/g, "");
}

const renderSettings = meshSettings();
const warning = "2 tailnet devices have no IPv4 address; Noli Mesh needs Tailscale IPv4 enabled";
const empty = (): MeshStatus => ({
  enabled: true, state: "online", instance_id: "local-device", name: "This device",
  peers: [], pairings: [], servers: [], controllers: [], error: null,
});
const section = (html: string, id: string) => {
  const match = html.match(new RegExp(`<section[^>]*aria-labelledby="${id}-heading"[^>]*>([\\s\\S]*?)</section>`));
  if (!match) throw new Error(`Missing MeshSettings section: ${id}`);
  return match[1]!;
};
/** The one settings row in `html` that names `name`. */
const row = (html: string, name: string) => {
  const rows = html.split('data-slot="settings-row"').slice(1).filter(row => row.includes(`>${name}<`));
  if (rows.length !== 1) throw new Error(`Expected one row for ${name}, found ${rows.length}`);
  return rows[0]!;
};
/** A row's action buttons; the application key's Copy button is checked on its own. */
const buttons = (html: string) => [...html.matchAll(/<button\b([^>]*)>([\s\S]*?)<\/button>/g)].filter(([, attrs]) => !/class="[^"]*\bcopy\b/.test(attrs!)).map(([, attrs, body]) => ({ label: body!.replace(/<[^>]+>/g, "").trim(), disabled: /\bdisabled\b/.test(attrs!) }));
const controller = (id: string, name: string) => ({ controller_id: id, name, created_ms: 1_700_000_000_000, generation: "g" });
const view = (id: string, role: MeshControllerView["role"], extra: Partial<MeshControllerView> = {}): MeshControllerView =>
  ({ controller_id: id, role, kind: null, client: null, connected: false, last_seen_ms: null, ...extra });

/** A phone, a server this device controls, another desktop that is both, and this device. */
const fleet = (): MeshStatus => ({
  ...empty(), name: "Studio Mac",
  peers: [
    { peer_id: "node-rack", instance_id: "rack", name: "Rack server", online: true, paired: true },
    { peer_id: "node-laptop", instance_id: "laptop", name: "Work laptop", online: true, paired: false },
  ],
  servers: [{ instance_id: "rack", peer_id: "node-rack", name: "Rack server" }],
  controllers: [controller("phone", "Pixel phone"), controller("laptop", "Work laptop")],
});
const fleetViews = (): MeshControllerView[] => [
  view("phone", "client_only", { kind: "mobile", client: "Noli 1.0 on Pixel phone", connected: true }),
  view("laptop", "server_capable", { kind: "desktop", last_seen_ms: Date.now() - 5 * 60_000 }),
];

test("online empty discovery renders the IPv4 instruction once instead of the generic empty state", async () => {
  const html = (await renderSettings)({ ...empty(), error: warning });
  expect(section(html, "servers")).toContain(warning);
  expect(section(html, "this-device")).not.toContain(warning);
  expect(html.split(warning)).toHaveLength(2);
  expect(html.match(/role="alert"/g)).toHaveLength(1);
  expect(html).not.toContain("No Noli servers found");
});

test("clean online empty discovery retains the normal empty instruction", async () => {
  const html = (await renderSettings)(empty());
  expect(section(html, "servers")).toContain("No Noli servers found");
  expect(html).not.toContain(warning);
  expect(html).not.toContain('role="alert"');
  // An empty request list is not a section of its own.
  expect(html).not.toContain("Pairing requests");
});

test("nonempty discovery keeps peers and the existing connection-level error", async () => {
  const html = (await renderSettings)({
    ...empty(), error: warning,
    peers: [{ peer_id: "peer", instance_id: "remote-device", name: "Other device", online: true, paired: false }],
  });
  expect(section(html, "this-device")).toContain(warning);
  expect(section(html, "servers")).not.toContain(warning);
  expect(section(html, "servers")).toContain("Other device");
  expect(html.match(/role="alert"/g)).toHaveLength(1);
  expect(html).not.toContain("No Noli servers found");
});

test("runtime errors remain in the connection section with reconnect controls", async () => {
  const error = "The mesh backend stopped unexpectedly";
  const html = (await renderSettings)({ ...empty(), state: "error", error });
  expect(section(html, "this-device")).toContain(error);
  expect(section(html, "this-device")).toContain("Reconnect to Tailscale");
  expect(section(html, "servers")).toContain("Connect to Tailscale to discover servers");
  expect(section(html, "servers")).not.toContain(error);
  expect(html.match(/role="alert"/g)).toHaveLength(1);
});

test("this device comes first, then servers, then the devices that control it", async () => {
  const html = (await renderSettings)(fleet(), fleetViews());
  const order = ["this-device", "servers", "clients"].map(id => html.indexOf(`aria-labelledby="${id}-heading"`));
  expect(order.every(index => index >= 0)).toBe(true);
  expect(order).toEqual([...order].sort((a, b) => a - b));
  const self = section(html, "this-device");
  expect(self).toContain("Studio Mac");
  expect(self).toContain("Server and controller");
  expect(buttons(self).map(button => button.label)).toEqual(["Disconnect", "Log out and reset"]);
});

test("a phone is a controller only: phone icon, no pairing, no fleet sync offer, revocable", async () => {
  const replicas: FleetReplicaView[] = [{ peer: "phone", machine_label: "Pixel phone", basis: "controller_only", controller: true }];
  const html = (await renderSettings)(fleet(), fleetViews(), replicas);
  expect(section(html, "servers")).not.toContain("Pixel phone");
  const phone = row(section(html, "clients"), "Pixel phone");
  expect(phone).toContain('data-icon="phone"');
  expect(phone).toContain("Controller only");
  expect(phone).toContain("Connected now");
  expect(phone).toContain("Noli 1.0 on Pixel phone");
  expect(buttons(phone).map(button => button.label)).toEqual(["Revoke"]);
  expect(html).not.toMatch(/data-icon="phone"[\s\S]*?>Pair</);
});


test("servers offer pairing until paired, then open and unpair", async () => {
  const servers = section((await renderSettings)(fleet(), fleetViews()), "servers");
  const rack = row(servers, "Rack server");
  expect(rack).toContain('data-icon="server"');
  expect(rack).toContain("Paired");
  expect(buttons(rack).map(button => button.label)).toEqual(["Open", "Unpair"]);
  const laptop = row(servers, "Work laptop");
  expect(buttons(laptop)).toEqual([{ label: "Pair", disabled: false }]);
  expect(laptop).toContain("Also controls this device");
});

test("a paired server that refused this device's fleet sync says so with the command its host runs (noli#142)", async () => {
  const refused: FleetReplicaView[] = [{ peer: "rack", machine_label: "Rack server", basis: "outgoing_server", controller: false, refused: true }];
  const rack = row(section((await renderSettings)(fleet(), fleetViews(), refused), "servers"), "Rack server");
  expect(rack).toContain("Fleet sync is off: Rack server has not allowed this device");
  expect(rack).toContain("<code>noli-server mesh replica local-device --allow</code>");
  expect(rack).not.toContain("Fleet sync on");
  const allowed = row(section((await renderSettings)(fleet(), fleetViews(), [{ ...refused[0]!, refused: false }]), "servers"), "Rack server");
  expect(allowed).not.toContain("Fleet sync is off");
});

test("another desktop is listed as a server and as a controller", async () => {
  const replicas: FleetReplicaView[] = [{ peer: "laptop", machine_label: "Work laptop", basis: "controller_only", controller: true }];
  const laptop = row(section((await renderSettings)(fleet(), fleetViews(), replicas), "clients"), "Work laptop");
  expect(laptop).toContain('data-icon="server"');
  expect(laptop).toContain(">Server<");
  expect(laptop).toContain("Last seen 5m ago");
  expect(buttons(laptop).map(button => button.label)).toEqual(["Allow fleet sync", "Revoke"]);
});

test("an unidentified controller is a client, never a phone or a pairable server", async () => {
  const status = { ...fleet(), controllers: [controller("mystery", "Old device")] };
  for (const views of [null, [view("mystery", "unknown")]]) {
    const html = (await renderSettings)(status, views);
    const mystery = row(section(html, "clients"), "Old device");
    expect(mystery).toContain('data-icon="remote"');
    expect(mystery).toContain(">Client<");
    expect(mystery).not.toContain("Controller only");
    expect(mystery).toContain("Not connected since pairing");
    expect(section(html, "servers")).not.toContain("Old device");
  }
});

test("without the server's views, only observed server ingress makes a controller a server", async () => {
  const html = (await renderSettings)(fleet(), null);
  expect(row(section(html, "clients"), "Work laptop")).toContain(">Server<");
  const phone = row(section(html, "clients"), "Pixel phone");
  expect(phone).toContain(">Client<");
  expect(phone).not.toContain('data-icon="phone"');
});

test("an offline or in-flight server cannot be paired", async () => {
  const status = fleet();
  status.peers[1]!.online = false;
  expect(buttons(row(section((await renderSettings)(status), "servers"), "Work laptop"))).toEqual([{ label: "Pair", disabled: true }]);
  const pairing = { ...fleet(), pairings: [{ request_id: "r", peer_id: "node-laptop", instance_id: "laptop", name: "Work laptop", direction: "outgoing", code: "", state: "pending", expires_ms: Date.now() + 60_000, error: null }] };
  const servers = section((await renderSettings)(pairing), "servers");
  expect(buttons(row(servers, "Work laptop"))).toEqual([{ label: "Pairing…", disabled: true }]);
});

test("each pairing request keeps its comparison and decisions in one named article", async () => {
  const request = { request_id: "r", peer_id: "node-phone", instance_id: "phone-new", name: "New phone", direction: "incoming", code: "abcd-ef01-2345-6789", state: "pending", expires_ms: Date.now() + 60_000, error: null };
  const html = section((await renderSettings)({ ...fleet(), pairings: [request] }), "pairing");
  const article = html.match(/<article[^>]*aria-label="Pairing with New phone"[^>]*>([\s\S]*?)<\/article>/)?.[1];
  expect(article).toBeDefined();
  expect(article).toContain('aria-label="Comparison emoji, in order: Book, Anchor, Trophy, Key, Dog, Mushroom, Octopus, Pig, Strawberry, Ball, Rooster"');
  expect(article).toContain('type="checkbox"');
  expect(buttons(article!).map(button => button.label)).toEqual(["Compare a code instead", "Reject", "Approve controller"]);
});

test("stale discovery records of one identity render one server row", async () => {
  const status = fleet();
  status.peers.unshift({ peer_id: "node-laptop-old", instance_id: "laptop", name: "Work laptop", online: false, paired: false });
  const laptop = row(section((await renderSettings)(status), "servers"), "Work laptop");
  expect(laptop).toContain("Online");
  expect(buttons(laptop)).toEqual([{ label: "Pair", disabled: false }]);
});

const request = (code: string, extra: Partial<MeshStatus["pairings"][number]> = {}): MeshStatus => ({
  ...fleet(),
  pairings: [{ request_id: "r1", peer_id: "node-phone", instance_id: "phone-2", name: "iPhone 16", direction: "incoming", code, state: "pending", expires_ms: Date.now() + 60_000, error: null, ...extra }],
});

test("a pending request shows its 11 named emoji, the code only on request, and says to compare the emoji", async () => {
  const pairing = section((await renderSettings)(request("7f3a-91c2-0b4e-d6a8"), fleetViews()), "pairing");
  expect(pairing).toContain("Compare the emoji on both devices, in order.");
  expect(pairing).toContain('aria-label="Comparison emoji, in order: Robot, Train, Book, Cactus, Hammer, Hat, Scissors, Butterfly, Aeroplane, Book, Panda"');
  expect(pairing.match(/<span class="name[^"]*">/g)).toHaveLength(11);
  expect(pairing).not.toContain("7f3a-91c2-0b4e-d6a8");
  expect(pairing).toContain("I compared the emoji on both devices and they match, in the same order.");
  expect(pairing).not.toMatch(/compared this code/);
  expect(buttons(pairing).map(button => button.label)).toEqual(["Compare a code instead", "Reject", "Approve controller"]);
  const outgoing = section((await renderSettings)(request("7f3a-91c2-0b4e-d6a8", { direction: "outgoing" })), "pairing");
  expect(outgoing).toContain("Waiting for iPhone 16 to compare these emoji and approve.");
});

test("a malformed code is never offered for approval", async () => {
  for (const state of ["pending", "approved"]) {
    const pairing = section((await renderSettings)(request("7F3A-91C2-0B4E-D6A8", { state }), fleetViews()), "pairing");
    expect(pairing).toContain("comparison code is malformed");
    expect(pairing).not.toContain('type="checkbox"');
    expect(buttons(pairing).map(button => button.label)).toEqual(["Reject"]);
  }
});

/** A pairing QR code for `empty()`'s identity: 21 modules, a dark top row. */
const hintCode = (instanceId = "local-device"): PairingHintCode => ({
  hint: { noli_pairing_hint: 1, instance_id: instanceId, name: "This device", expires_ms: Date.UTC(2030, 0, 1, 12, 30) },
  payload: "{}",
  rows: ["1".repeat(21), ...Array.from({ length: 20 }, () => "10".repeat(10) + "1")],
});

test("pairing a phone starts from a QR code that is offered only while online", async () => {
  const online = section((await renderSettings)(empty()), "clients");
  expect(buttons(online).filter(button => button.label === "Pair a phone")).toEqual([{ label: "Pair a phone", disabled: false }]);
  expect(online).not.toContain("<svg");
  for (const state of ["needs_login", "error", "disabled"]) {
    const offline = section((await renderSettings)({ ...empty(), state }), "clients");
    expect(buttons(offline).filter(button => button.label === "Pair a phone")).toEqual([{ label: "Pair a phone", disabled: true }]);
  }
});

test("a shown QR code renders the device code and replaces Pair a phone with Hide", async () => {
  const clients = section((await renderSettings)(empty(), null, null, hintCode()), "clients");
  const qr = clients.match(/<svg[^>]*aria-label="Pairing QR code for This device"[^>]*>([\s\S]*?)<\/svg>/);
  expect(qr?.[0]).toContain('viewBox="-4 -4 29 29"');
  expect(qr?.[1]).toContain('fill="#fff"');
  expect(qr?.[1]).toContain(`d="M0 0h21v1h-21z`);
  expect(buttons(clients).map(button => button.label)).toContain("Hide QR code");
  expect(buttons(clients).map(button => button.label)).not.toContain("Pair a phone");
});

test("a QR code for a reset identity or an offline node is never shown", async () => {
  for (const [status, code] of [[empty(), hintCode("old-identity")], [{ ...empty(), state: "needs_login" }, hintCode()]] as const) {
    const clients = section((await renderSettings)(status, null, null, code), "clients");
    expect(clients).not.toContain("<svg");
    expect(buttons(clients).map(button => button.label)).toContain("Pair a phone");
  }
});
