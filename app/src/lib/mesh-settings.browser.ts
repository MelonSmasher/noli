// Real app + synthetic IPC in Chromium. Included in `bun run test:browser`.
// Settings → Noli Mesh with a phone, a server, another desktop and this device (noli#325).
import { afterAll, expect, test } from "bun:test";
import { createServer } from "vite";
import type { ViteDevServer } from "vite";

let view: Bun.WebView | null = null;
let server: ViteDevServer | undefined;
const required = process.env.NOLI_BROWSER_TESTS_REQUIRED === "1";
try {
  const noSandbox = process.env.NOLI_BROWSER_NO_SANDBOX === "1" && process.getuid?.() === 0;
  // Ignore host Reduce Motion settings (e.g. GitHub macOS runners).
  view = new Bun.WebView({ backend: { type: "chrome", url: false, path: process.env.BUN_CHROME_PATH || undefined, argv: [...(noSandbox ? ["--no-sandbox"] : []), "--force-prefers-no-reduced-motion"] }, width: 1280, height: 2000 });
} catch (error) {
  if (required) throw error;
  console.warn(`Skipping Noli Mesh settings browser tests: ${String(error)}`);
}
afterAll(async () => { view?.close(); await server?.close(); });
const evaluate = <T = unknown>(code: string) => view!.evaluate<T>(code);
async function waitFor(condition: string) {
  const deadline = performance.now() + 30_000;
  while (!(await evaluate<boolean>(condition))) {
    if (performance.now() > deadline) throw new Error(`Browser condition timed out: ${condition}`);
    await Bun.sleep(25);
  }
}
async function settle() {
  await evaluate(`(() => { const { promise, resolve } = Promise.withResolvers(); requestAnimationFrame(() => requestAnimationFrame(resolve)); return promise; })()`);
}
async function click(selector: string) {
  await waitFor(`!!document.querySelector(${JSON.stringify(selector)})?.checkVisibility()`);
  await evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
}
/** Saves the Noli Mesh page, its whole height (or just `selector`), in both themes. */
async function capture(name: string, selector = ".settings") {
  const out = process.env.NOLI_BROWSER_SCREENSHOT_DIR;
  if (!out) return;
  for (const value of ["light", "dark"] as const) {
    await view!.cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value }] });
    await waitFor(`document.documentElement.style.colorScheme === ${JSON.stringify(value)}`);
    // No focus ring or tooltip from the navigation clicks.
    await evaluate(`document.activeElement?.blur()`);
    await settle();
    const page = await evaluate<{ x: number; y: number; width: number; height: number }>(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: r.left, y: r.top, width: r.width, height: r.height }; })()`);
    const shot = await view!.cdp("Page.captureScreenshot", { format: "png", clip: { ...page, scale: 1 } }) as { data: string };
    await Bun.write(`${out}/${name}-${value}.png`, Buffer.from(shot.data, "base64"));
  }
  await view!.cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "light" }] });
}

// The local helper's status and the local server's views of a fleet: this Mac; a paired rack
// server (the fixture's remote machine, so Open finds it); another desktop that is both a server
// to pair with and a controller here; an offline server; two phones; one controller that hasn't
// connected since pairing; and an incoming request from a new phone.
const meshShell = `(() => {
  const internals = window.__TAURI_INTERNALS__, base = internals.invoke.bind(internals);
  const now = Date.now(), minute = 60_000;
  const id = (c) => c.repeat(64);
  const status = {
    enabled: true, state: "online", auth_url: null, error: null, instance_id: id("0"), name: "Studio Mac", context_api: 1,
    peers: [
      { peer_id: "node-rack", instance_id: "fixture-remote", name: "Rack server", online: true, paired: true },
      { peer_id: "node-laptop", instance_id: id("2"), name: "Work laptop", online: true, paired: false },
      { peer_id: "node-build", instance_id: id("3"), name: "Build box", online: false, paired: false },
      // An old Tailscale node of the laptop: one application identity, listed once.
      { peer_id: "node-laptop-old", instance_id: id("2"), name: "Work laptop", online: false, paired: false },
    ],
    servers: [{ instance_id: "fixture-remote", peer_id: "node-rack", name: "Rack server" }],
    controllers: [
      { controller_id: id("4"), name: "Pixel 9", created_ms: now - 30 * 24 * 60 * minute, generation: "g" },
      { controller_id: id("5"), name: "iPad Air", created_ms: now - 10 * 24 * 60 * minute, generation: "g" },
      { controller_id: id("2"), name: "Work laptop", created_ms: now - 60 * 24 * 60 * minute, generation: "g" },
      { controller_id: id("6"), name: "Old device", created_ms: now - 90 * 24 * 60 * minute, generation: "g" },
    ],
    pairings: [{ request_id: "r1", peer_id: "node-phone", instance_id: id("7"), name: "iPhone 16", direction: "incoming", code: "7f3a-91c2-0b4e-d6a8", state: "pending", expires_ms: now + 110_000, error: null }],
  };
  const views = [
    { controller_id: id("4"), role: "client_only", kind: "mobile", client: "Noli 0.9.0 on Pixel 9", connected: true, last_seen_ms: now - 2 * minute },
    { controller_id: id("5"), role: "client_only", kind: "mobile", client: "Noli 0.9.0 on iPad Air", connected: false, last_seen_ms: now - 3 * 60 * minute },
    { controller_id: id("2"), role: "server_capable", kind: "desktop", client: "Noli 0.9.0 on work-laptop", connected: false, last_seen_ms: now - 5 * minute },
    { controller_id: id("6"), role: "unknown", kind: null, client: null, connected: false, last_seen_ms: null },
  ];
  // ?refusedServer: the rack server's host has not allowed this device's fleet sync, and nothing
  // controls this device, so only the paired server makes the page read fleet sync (noli#142).
  const refusedServer = new URLSearchParams(location.search).has("refusedServer");
  if (refusedServer) status.controllers = [];
  const replicas = [
    { peer: "fixture-remote", machine_label: "Rack server", basis: "outgoing_server", controller: false, refused: refusedServer },
    { peer: id("4"), machine_label: "Pixel 9", basis: "controller_only", controller: true },
    { peer: id("5"), machine_label: "iPad Air", basis: "controller_only", controller: true },
    { peer: id("2"), machine_label: "Work laptop", basis: "controller_only", controller: true },
    { peer: id("6"), machine_label: "Old device", basis: "controller_only", controller: true },
  ];
  // ?olderServer: this device's server predates mesh.controllers@1. It would close the
  // connection on that unknown command, so any such call is recorded as a failure.
  const olderServer = new URLSearchParams(location.search).has("olderServer");
  // A pairing QR code for this device; its modules are a synthetic pattern, not a real code.
  const hintCode = {
    hint: { noli_pairing_hint: 1, instance_id: status.instance_id, name: status.name, expires_ms: now + 10 * minute },
    payload: "{}",
    rows: Array.from({ length: 25 }, (_, y) => Array.from({ length: 25 }, (_, x) => ((x * 7 + y * 3) % 5 < 2 || (x < 7 && y < 7)) ? "1" : "0").join("")),
  };
  window.__meshFixture = { requests: [], id, controllerCalls: 0, hintCalls: 0 };
  internals.invoke = async (cmd, args = {}, options) => {
    // A current server advertises the controller list; an older one doesn't and isn't asked.
    if (cmd === "client_machines") {
      const machines = await base(cmd, args, options);
      if (!olderServer) for (const view of machines) if (view.machine.transport.kind === "local" && view.state.server) view.state.server.features = ["mesh.controllers@1"];
      return machines;
    }
    if (cmd === "mesh_status") return structuredClone(status);
    if (cmd === "mesh_pairing_hint") { window.__meshFixture.hintCalls += 1; return structuredClone(hintCode); }
    if (cmd === "mesh_request") { window.__meshFixture.requests.push(args.request); return null; }
    if (cmd === "client_call" && args.call?.command?.command === "mesh.controllers") {
      window.__meshFixture.controllerCalls += 1;
      if (olderServer) throw { code: "connection.closed", message: "The server closed the connection on an unknown command.", class: "unavailable", retry: "after_reconnect" };
      return structuredClone({ command: "mesh.controllers", result: views });
    }
    if (cmd === "client_call" && args.call?.command?.command === "gateway" && args.call.command.request.op === "fleet.replicas") return structuredClone({ command: "gateway", result: { op: "fleet.replicas", result: replicas } });
    return base(cmd, args, options);
  };
})()`;

/** The settings row in `section` naming `name`: its labels, buttons and icon. */
const row = (section: string, name: string) => evaluate<{ text: string; buttons: { label: string; disabled: boolean }[]; icon: string | null } | null>(`(() => {
  const rows = [...document.querySelectorAll('#${section} [data-slot="settings-row"]')].filter(row => row.querySelector('.device-name')?.textContent === ${JSON.stringify(name)});
  if (rows.length !== 1) return null;
  const [found] = rows;
  return { text: found.textContent, buttons: [...found.querySelectorAll('button:not(.copy)')].map(b => ({ label: b.textContent.trim(), disabled: b.disabled })), icon: found.querySelector('.device-icon [data-icon], .device-icon svg')?.outerHTML ?? null };
})()`);

/** Opens Settings → Noli Mesh in the dev build with the fixture, `query` added to its URL. */
async function openMesh(query = "") {
  if (!server) {
    server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false }, clearScreen: false });
    await server.listen();
    const fixture = await Bun.file(new URL("../../scripts/background-profile/ipc.js", import.meta.url)).text();
    await view!.navigate("about:blank");
    await view!.cdp("Page.addScriptToEvaluateOnNewDocument", { source: `${fixture}\n${meshShell}` });
    await view!.cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "light" }] });
  }
  const address = server.httpServer!.address();
  if (!address || typeof address === "string") throw new Error("Missing fixture server address");
  await view!.navigate(`http://127.0.0.1:${address.port}/?replies=2&older=0&backgroundThreads=0${query}`);
  await waitFor(`!!document.querySelector('.settings, #inbox-sidebar .app-nav [data-view="settings"]')?.checkVisibility()`);
  if (!(await evaluate<boolean>(`!!document.querySelector('.settings')?.checkVisibility()`))) await click('#inbox-sidebar .app-nav [data-view="settings"]');
  await click('.settings nav [aria-label="Mesh"]');
  await waitFor(`!!document.querySelector('#servers [data-slot="settings-row"]')`);
}

test.skipIf(!view)("Noli Mesh lists this device, servers and controllers, and never offers to pair with a phone", async () => {
  await openMesh();
  await waitFor(`document.querySelector('#clients')?.textContent.includes('Controller only')`);

  // T3's order: this device, then servers, then the devices that control it.
  const order = await evaluate<string[]>(`[...document.querySelectorAll('.settings main section[id]')].map(s => s.id)`);
  expect(order).toEqual(["this-device", "pairing", "servers", "clients"]);
  expect(await evaluate<string>(`document.querySelector('#this-device h2').textContent`)).toBe("Studio Mac");

  // Servers: pair, then open and unpair. Phones are never listed.
  expect((await row("servers", "Rack server"))!.buttons.map(b => b.label)).toEqual(["Open", "Unpair"]);
  expect((await row("servers", "Work laptop"))!.buttons).toEqual([{ label: "Pair", disabled: false }]);
  expect((await row("servers", "Build box"))!.buttons).toEqual([{ label: "Pair", disabled: true }]);
  for (const phone of ["Pixel 9", "iPad Air", "iPhone 16"]) expect(await row("servers", phone)).toBeNull();

  // Controllers: phones are controller-only with no pairing or fleet sync offer.
  for (const phone of ["Pixel 9", "iPad Air"]) {
    const found = (await row("clients", phone))!;
    expect(found.text).toContain("Controller only");
    expect(found.buttons.map(b => b.label)).toEqual(["Revoke"]);
  }
  expect((await row("clients", "Pixel 9"))!.text).toContain("Connected now");
  // Rows show a short application key; the full one is in its tooltip and copied whole.
  const key = "4".repeat(64);
  expect((await row("clients", "Pixel 9"))!.text).not.toContain(key);
  expect((await row("clients", "Pixel 9"))!.text).toContain("44444444…44444444");
  await evaluate(`(window.__copied = [], Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async text => { window.__copied.push(text); } } }))`);
  await evaluate(`document.querySelector('#clients [aria-label="Copy application key ${key}"]').click()`);
  await waitFor(`window.__copied.length === 1`);
  expect(await evaluate<string[]>(`window.__copied`)).toEqual([key]);
  expect(await evaluate<string | null>(`document.querySelector('#clients [data-tooltip="${key}"]')?.textContent ?? null`)).toBe("44444444…44444444");
  // This device's identity row keeps the full key to compare.
  expect(await evaluate<string>(`document.querySelector('#this-device').textContent`)).toContain("0".repeat(64));
  expect((await row("clients", "iPad Air"))!.text).toContain("Last seen 3h ago");
  const laptop = (await row("clients", "Work laptop"))!;
  expect(laptop.text).toContain("Server");
  expect(laptop.buttons.map(b => b.label)).toEqual(["Allow fleet sync", "Revoke"]);
  const unknown = (await row("clients", "Old device"))!;
  expect(unknown.text).toContain("Client");
  expect(unknown.text).not.toContain("Controller only");
  // Pair buttons are for servers only; "Pair a phone" shows this device's QR code instead.
  expect(await evaluate<number>(`[...document.querySelectorAll('.settings main button')].filter(b => /^Pair/.test(b.textContent.trim()) && b.textContent.trim() !== 'Pair a phone').length`)).toBe(2);

  await capture("01-mesh-devices");

  // The phone's request shows 11 emoji, each named under it in equal cells, with the code behind a toggle (noli#328).
  const grid = await evaluate<{ label: string; names: string[]; hidden: boolean; widths: number[]; below: boolean; text: string }>(`(() => {
    const grid = document.querySelector('#pairing .emoji-grid');
    const cells = [...grid.querySelectorAll('li')];
    return {
      label: grid.getAttribute('aria-label'),
      names: cells.map(cell => cell.querySelector('.name').textContent),
      hidden: cells.every(cell => cell.querySelector('.glyph').getAttribute('aria-hidden') === 'true'),
      widths: [...new Set(cells.map(cell => Math.round(cell.getBoundingClientRect().width)))],
      below: cells.every(cell => cell.querySelector('.name').getBoundingClientRect().top >= cell.querySelector('.glyph').getBoundingClientRect().bottom),
      text: document.querySelector('#pairing').textContent,
    };
  })()`);
  const names = ["Robot", "Train", "Book", "Cactus", "Hammer", "Hat", "Scissors", "Butterfly", "Aeroplane", "Book", "Panda"];
  expect(grid.names).toEqual(names);
  expect(grid.label).toBe(`Comparison emoji, in order: ${names.join(", ")}`);
  expect(grid.hidden).toBe(true);
  expect(grid.widths).toHaveLength(1);
  expect(grid.below).toBe(true);
  expect(grid.text).toContain("I compared the emoji on both devices and they match, in the same order.");
  // Two balanced rows (6 + 5) here, one row of 11 when the card is wide enough, and 6 + 5 again
  // when narrow; cells stay equal and read left to right, top to bottom.
  const layout = (width: string) => evaluate<{ rows: string[][]; widths: number[] }>(`(() => {
    const view = document.querySelector('#pairing .comparison-view');
    view.style.width = ${JSON.stringify(width)};
    const cells = [...view.querySelectorAll('.emoji-grid li')].map(cell => ({ rect: cell.getBoundingClientRect(), name: cell.querySelector('.name').textContent }));
    const rows = [];
    for (const cell of cells) {
      const last = rows.at(-1);
      if (last && Math.abs(last.top - cell.rect.top) < 2) { last.names.push(cell.name); last.left.push(cell.rect.left); }
      else rows.push({ top: cell.rect.top, names: [cell.name], left: [cell.rect.left] });
    }
    const ordered = rows.every((row, i) => row.left.every((x, j) => j === 0 || x > row.left[j - 1]) && (i === 0 || row.top > rows[i - 1].top));
    view.style.width = "";
    return { rows: ordered ? rows.map(row => row.names) : [], widths: [...new Set(cells.map(cell => Math.round(cell.rect.width)))] };
  })()`);
  for (const width of ["", "360px"]) {
    const { rows, widths } = await layout(width);
    expect(rows).toEqual([names.slice(0, 6), names.slice(6)]);
    expect(widths).toHaveLength(1);
  }
  const wide = await layout("1000px");
  expect(wide.rows).toEqual([names]);
  expect(wide.widths).toEqual([84]);
  expect(grid.text).not.toContain("7f3a-91c2-0b4e-d6a8");
  await capture("02-pairing-emoji", "#pairing");

  const toggle = `[...document.querySelectorAll('#pairing button')].find(b => /^Compare (a code|emoji) instead$/.test(b.textContent.trim()))`;
  await evaluate(`${toggle}.click()`);
  await waitFor(`document.querySelector('#pairing .code')?.textContent === '7f3a-91c2-0b4e-d6a8'`);
  expect(await evaluate<boolean>(`!document.querySelector('#pairing .emoji-grid')`)).toBe(true);
  expect(await evaluate<string>(`${toggle}.textContent.trim()`)).toBe("Compare emoji instead");
  expect(await evaluate<string>(`document.querySelector('#pairing label.comparison').textContent.trim()`)).toBe("I compared this code on both devices and they match.");
  await capture("03-pairing-code", "#pairing");
  await evaluate(`${toggle}.click()`);
  await waitFor(`document.querySelectorAll('#pairing .emoji-grid li').length === 11`);
  expect(await evaluate<string>(`document.querySelector('#pairing label.comparison').textContent.trim()`)).toBe("I compared the emoji on both devices and they match, in the same order.");

  // Pairing a server sends that server's discovery node, and only that.
  await evaluate(`[...document.querySelectorAll('#servers button')].find(b => b.textContent.trim() === 'Pair').click()`);
  await waitFor(`window.__meshFixture.requests.length === 1`);
  expect(await evaluate<unknown>(`window.__meshFixture.requests[0]`)).toEqual({ op: "pair_start", peer_id: "node-laptop" });

  // Open shows the paired server's machine in Settings → Machines.
  await evaluate(`[...document.querySelectorAll('#servers button')].find(b => b.textContent.trim() === 'Open').click()`);
  await waitFor(`document.querySelector('.settings nav [aria-label="Machines"]')?.getAttribute('aria-current') === 'page'`);
}, 120_000);

// noli#27: the QR code only lets a phone preselect this device. Showing it reads the helper's
// status through the shell and sends no mesh request; pairing still needs the phone's request.
test.skipIf(!view)("Pair a phone shows this device's QR code and changes no pairing state", async () => {
  await openMesh();
  const pairPhone = `[...document.querySelectorAll('#clients button')].find(b => b.textContent.trim() === 'Pair a phone')`;
  await waitFor(`!!(${pairPhone}) && !(${pairPhone}).disabled`);
  await evaluate(`${pairPhone}.click()`);
  await waitFor(`!!document.querySelector('#mesh-pairing-hint svg.qr')`);
  const shown = await evaluate<{ label: string; box: string; side: number }>(`(() => {
    const svg = document.querySelector('#mesh-pairing-hint svg.qr');
    return { label: svg.getAttribute('aria-label'), box: svg.getAttribute('viewBox'), side: Math.round(svg.getBoundingClientRect().width) };
  })()`);
  expect(shown.label).toBe("Pairing QR code for Studio Mac");
  expect(shown.box).toBe("-4 -4 33 33");
  expect(shown.side).toBe(200);
  expect(await evaluate<number>(`window.__meshFixture.hintCalls`)).toBe(1);
  expect(await evaluate<unknown[]>(`window.__meshFixture.requests`)).toEqual([]);
  await capture("04-pairing-qr", "#clients");
  await evaluate(`[...document.querySelectorAll('#clients button')].find(b => b.textContent.trim() === 'Hide QR code').click()`);
  await waitFor(`!document.querySelector('#mesh-pairing-hint')`);
  expect(await evaluate<unknown[]>(`window.__meshFixture.requests`)).toEqual([]);
}, 120_000);

// An older local server has no mesh.controllers and closes the connection on that unknown
// command (every poll would repeat it). The page must not send it, and must fall back to
// discovery evidence: a discovered desktop is a server, and nobody is called a phone.
test.skipIf(!view)("with a server that doesn't advertise mesh.controllers@1, the page never asks and roles come from discovery", async () => {
  await openMesh("&olderServer");
  // Two poll rounds: the first poll runs at once, the next after 2 s while nothing changes.
  await waitFor(`!!document.querySelector('#clients')?.textContent.includes('Pixel 9')`);
  await Bun.sleep(2_500);
  expect(await evaluate<number>(`window.__meshFixture.controllerCalls`)).toBe(0);
  const laptop = (await row("clients", "Work laptop"))!;
  expect(laptop.text).toContain("Server");
  for (const name of ["Pixel 9", "iPad Air", "Old device"]) {
    const found = (await row("clients", name))!;
    expect(found.text).toContain("Client");
    expect(found.text).not.toContain("Controller only");
  }
  expect(await evaluate<boolean>(`document.querySelector('#clients').textContent.includes('Controller only')`)).toBe(false);
  // The page stays usable: pairing a server still goes through.
  await evaluate(`[...document.querySelectorAll('#servers button')].find(b => b.textContent.trim() === 'Pair').click()`);
  await waitFor(`window.__meshFixture.requests.length === 1`);
  expect(await evaluate<number>(`window.__meshFixture.controllerCalls`)).toBe(0);
}, 120_000);

// noli#142: a server this device controls refused its fleet sync. The row says so, with the
// command its host runs to allow this device, and never claims fleet sync is on.
test.skipIf(!view)("a paired server that refused this device's fleet sync shows how its host allows it", async () => {
  await openMesh("&refusedServer");
  await waitFor(`!!document.querySelector('#servers')?.textContent.includes('Fleet sync is off')`);
  const rack = (await row("servers", "Rack server"))!;
  expect(rack.text).toContain("Rack server has not allowed this device to sync fleet settings, provider accounts and forge accounts");
  expect(rack.text).toContain(`noli-server mesh replica ${"0".repeat(64)} --allow`);
  expect(rack.text).not.toContain("Fleet sync on");
  expect(rack.buttons.map(b => b.label)).toEqual(["Open", "Unpair"]);
  await capture("05-mesh-refused-server", "#servers");
}, 120_000);
