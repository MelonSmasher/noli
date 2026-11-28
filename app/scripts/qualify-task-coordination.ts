// Run only in the scheduled fleet window against two marked disposable roots.
// The servers, native accounts, projects and mutual Mesh/settings grants are real.
import assert from "node:assert/strict";
import { mkdir, open, realpath, constants } from "node:fs/promises";
import { dirname, join, resolve, basename } from "node:path";
import { tmpdir } from "node:os";
import { repositoryKey } from "../src/lib/task-coordination";
import type { ForgeRepositoryRef, TaskStartRequest, TaskCoordinationRequest, TaskCoordinationResponse, TaskCoordinatorSelection, TaskCoordinationStatus, UiCommand, UiCommandResult } from "@melonsmasher/noli-contracts";
type Machine = { ssh: string; driver: string; root: string; packagedServer: string; packagedSha256: string;
  packageArchive: string; packageMember: string; packageSha256: string; start: TaskStartRequest; probeStart: TaskStartRequest;
  ui: { endpoint: string; sessionId: string; provider: "tauri-driver" | "crabnebula"; remotePort: number;
    pid: number; executable: string; sha256: string; driverPid: number; driverExecutable: string; driverSha256: string; machineId: string };
  renderer?: { cdp: string; origin: string; pid: number; executable: string; sha256: string; remotePort: number } };
type Manifest = { runId: string; machines: [Machine, Machine]; evidence: string };
type Identity = { server_id: string; package_sha256: string; process: { pid: number; started: string; executable: string; executable_sha256: string; os: string; arch: string } };
type Reply = { ok: boolean; result?: UiCommandResult; error?: { code: string; message: string }; mesh?: { instance_id: string; state: string; servers: { instance_id: string }[] };
  identity?: Identity; authenticated?: { server: { server_id: string; os: string; arch: string }; session: { method: string } }; app_identity?: Identity["process"]; native_driver?: Identity["process"]; renderer_identity?: Identity["process"]; native_proof?: boolean };
const manifest = await Bun.file(process.argv[2] ?? "").json() as Manifest;
const rendererOnly = process.argv.includes("--renderer-only");
assert.match(manifest.runId, /^[0-9a-f-]{36}$/);
assert.equal(manifest.machines.length, 2);
assert.notEqual(manifest.machines[0].ssh, manifest.machines[1].ssh, "Use two distinct fleet hosts.");
assert.equal(process.env.NOLI_TASK_COORDINATION_DISPOSABLE, "1", "Authorize only preconfigured disposable fleet roots and applications.");
const evidenceParent = await realpath(dirname(resolve(manifest.evidence)));
assert(evidenceParent.startsWith(`${await realpath(tmpdir())}/`) || evidenceParent.startsWith(`${await realpath("/tmp")}/`), "Store evidence in a disposable temporary directory.");
// The requested destination is a NEW private directory, not a file whose
// existing symlink/hard link Bun.write could follow. mkdir is exclusive.
const evidenceDirectory = join(evidenceParent, basename(resolve(manifest.evidence)));
await mkdir(evidenceDirectory, { mode: 0o700 });
assert.equal(await realpath(evidenceDirectory), evidenceDirectory);
const evidenceFile = await open(join(evidenceDirectory, "evidence.json"), constants.O_CREAT | constants.O_EXCL | constants.O_RDWR | constants.O_NOFOLLOW, 0o600);
const screenshots = join(evidenceDirectory, "screenshots");
await mkdir(screenshots, { mode: 0o700 });
const mounted = new Map<Machine, { page: NativePage; failures: string[]; app: Reply }>();
const identities = new Map<Machine, Reply>();
let evidenceWrite = Promise.resolve();
function persist(complete = false) {
  const content = JSON.stringify({ runId: manifest.runId, complete: !rendererOnly && complete, rendererOnlyComplete: rendererOnly && complete,
    qualification: complete ? rendererOnly ? "renderer-only-390px-coordinator-layout-not-native-acceptance" : "two-machine-package-bound-server-rpc-and-native-webdriver-controls" : null,
    officialRuntimeExecutionProvedByThisScript: false, nativeAppDistributionMembershipProvedByThisScript: false, evidence }, null, 2);
  evidenceWrite = evidenceWrite.then(async () => {
    const metadata = await evidenceFile.stat(); assert(metadata.isFile() && metadata.nlink === 1);
    await evidenceFile.truncate(0); await evidenceFile.write(content, 0, "utf8"); await evidenceFile.sync();
  });
  return evidenceWrite;
}

// Native mode uses standard WebDriver against a prepared disposable native app.
// Chrome/CDP, injected stores, IPC mocks and product test plugins cannot prove
// native interaction. No macOS provider is installed or purchased here.
const elementKey = "element-6066-11e4-a52e-4f735466cecf";
type ElementRef = Record<typeof elementKey, string>;
class NativePage {
  constructor(readonly machine: Machine) {}
  async command<T>(method: string, path: string, body?: object): Promise<T> {
    const response = await fetch(`${this.machine.ui.endpoint.replace(/\/$/, "")}/session/${encodeURIComponent(this.machine.ui.sessionId)}${path}`, { method,
      headers: { "Content-Type": "application/json" }, body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(30_000), redirect: "error" });
    const payload = await response.json() as { value: T & { error?: string; message?: string } };
    assert(response.ok && !payload.value?.error, payload.value?.message ?? "Native WebDriver command failed");
    return payload.value;
  }
  evaluate<T, A>(fn: (argument: A) => T, argument?: A): Promise<Awaited<T>> {
    return this.command("POST", "/execute/sync", { script: `return (${fn.toString()})(arguments[0]);`, args: [argument ?? null] });
  }
  getByRole(role: string, options?: { name?: string; exact?: boolean }) { return new NativeLocator(this, [{ role, name: options?.name }]); }
  getByLabel(name: string, _options?: { exact: boolean }) { return new NativeLocator(this, [{ label: name }]); }
  async setWindowSize(size: { width: number; height: number }) {
    await this.command("POST", "/window/rect", size);
    const rect = await this.command<{ width: number; height: number }>("GET", "/window/rect");
    const viewport = await this.evaluate(() => ({ width: window.innerWidth, height: window.innerHeight, reducedMotion: matchMedia("(prefers-reduced-motion: reduce)").matches }));
    assert.equal(rect.width, size.width, "Observe the actual supported native window, not an emulated Chromium viewport.");
    assert(viewport.width > 0 && viewport.width <= rect.width && viewport.height > 0 && viewport.height <= rect.height);
    return { requested: size, rect, viewport };
  }
  async screenshot(options: { path: string; fullPage: boolean }) {
    const bytes = await this.command<string>("GET", "/screenshot");
    const file = await open(options.path, constants.O_CREAT | constants.O_EXCL | constants.O_WRONLY | constants.O_NOFOLLOW, 0o600);
    try { await file.writeFile(Buffer.from(bytes, "base64")); } finally { await file.close(); }
  }
  keyboard = { press: async (key: string) => {
    assert.equal(key, "Enter");
    await this.command("POST", "/actions", { actions: [{ type: "key", id: "native-keyboard", actions: [{ type: "keyDown", value: "\uE007" }, { type: "keyUp", value: "\uE007" }] }] });
    await this.command("DELETE", "/actions");
  } };
}
type Query = { role?: string; name?: string; label?: string; css?: string; text?: string };
class NativeLocator {
  constructor(readonly page: NativePage, readonly queries: Query[]) {}
  locator(css: string) { return new NativeLocator(this.page, [...this.queries, { css }]); }
  getByRole(role: string, options?: { name?: string; exact?: boolean }) { return new NativeLocator(this.page, [...this.queries, { role, name: options?.name }]); }
  getByLabel(label: string, _options?: { exact: boolean }) { return new NativeLocator(this.page, [...this.queries, { label }]); }
  filter(options: { hasText: string }) { return new NativeLocator(this.page, [...this.queries.slice(0, -1), { ...this.queries.at(-1), text: options.hasText }]); }
  async elements(): Promise<ElementRef[]> {
    return this.page.evaluate(queries => {
      let roots: (Document | Element)[] = [document];
      for (const query of queries) {
        const found: Element[] = [];
        for (const root of roots) {
          const candidates = [...root.querySelectorAll(query.css ?? "*")];
          for (const element of candidates) {
            if (query.label !== undefined && !["INPUT", "SELECT", "TEXTAREA"].includes(element.tagName)) continue;
            if (query.label === undefined && (element.closest("[hidden]") || element.getAttribute("aria-hidden") === "true" || !element.getClientRects().length)) continue;
            const control = element as HTMLInputElement;
            const implicit: Record<string, string> = { BUTTON: "button", ARTICLE: "article", SELECT: "combobox", SECTION: element.hasAttribute("aria-label") ? "region" : "", INPUT: control.type === "checkbox" ? "checkbox" : "textbox" };
            const role = element.getAttribute("role") ?? implicit[element.tagName];
            const labelText = (label: Element) => { const copy = label.cloneNode(true) as Element; copy.querySelectorAll("input,select,textarea,button").forEach(control => control.remove()); return copy.textContent?.trim() ?? ""; };
            const labelled = element.getAttribute("aria-labelledby")?.split(/\s+/).map(id => { const label = document.getElementById(id); return label ? labelText(label) : ""; }).join(" ");
            const labels = "labels" in element ? [...(control.labels ?? [])].map(labelText).join(" ") : "";
            const name = (element.getAttribute("aria-label") ?? labelled ?? (labels || element.textContent?.trim() || "")).replace(/\s+/g, " ").trim();
            if (query.role && role !== query.role || query.name !== undefined && name !== query.name || query.label !== undefined && name !== query.label
              || query.text !== undefined && !element.textContent?.includes(query.text)) continue;
            found.push(element);
          }
        }
        roots = [...new Set(found)];
      }
      return roots;
    }, this.queries) as unknown as Promise<ElementRef[]>;
  }
  async one() { const elements = await this.elements(); assert.equal(elements.length, 1, "Native mounted control must be unambiguous"); return elements[0]; }
  async evaluate<T>(fn: (element: HTMLElement) => T): Promise<T> {
    return this.page.command("POST", "/execute/sync", { script: `return (${fn.toString()})(arguments[0]);`, args: [await this.one()] });
  }
  async click() { const element = await this.one(); await this.page.command("POST", `/element/${element[elementKey]}/click`, {}); }
  async fill(value: string) { const element = await this.one(); await this.page.command("POST", `/element/${element[elementKey]}/clear`, {}); await this.page.command("POST", `/element/${element[elementKey]}/value`, { text: value }); }
  async selectOption(value: string) {
    const select = await this.one();
    const controls = await this.page.command<{ trigger: ElementRef; option: ElementRef }>("POST", "/execute/sync", { script: `
      const select=arguments[0], value=arguments[1];
      const index=Array.from(select.options).findIndex(option=>option.value===value);
      const trigger=select.nextElementSibling;
      const menu=document.getElementById(trigger?.getAttribute('aria-controls'));
      const option=menu?.querySelectorAll('[role="option"]')[index];
      if(index<0 || !trigger || !option) throw new Error('Actual styled-select option is absent');
      return {trigger,option};`, args: [select, value] });
    await this.page.command("POST", `/element/${controls.trigger[elementKey]}/click`, {});
    await this.page.command("POST", `/element/${controls.option[elementKey]}/click`, {});
    assert.equal(await this.evaluate(element => { const select = element as unknown as HTMLSelectElement; return select.value; }), value);
  }
  async check() { if (!await this.evaluate(element => (element as HTMLInputElement).checked)) await this.click(); }
  async focus() { await this.evaluate(element => element.focus()); }
  innerText() { return this.evaluate(element => element.innerText); }
  async waitFor(_options: { state: "visible" }) { await until(async () => (await this.elements()).length === 1 && await this.evaluate(element => element.getClientRects().length > 0)); }
}
async function until(check: () => Promise<boolean>) { const deadline = Date.now() + 30_000; while (!await check()) { assert(Date.now() < deadline, "Mounted native assertion did not become true"); await Bun.sleep(100); } }
function expect(locator: NativeLocator) {
  return {
    toHaveCount: (count: number) => until(async () => (await locator.elements()).length === count),
    toContainText: (text: string) => until(async () => (await locator.elements()).length === 1 && (await locator.innerText()).includes(text)),
    toBeDisabled: () => until(async () => (await locator.elements()).length === 1 && await locator.evaluate(element => { const button = element as HTMLButtonElement; return button.disabled; })),
    toBeEnabled: () => until(async () => (await locator.elements()).length === 1 && await locator.evaluate(element => { const button = element as HTMLButtonElement; return !button.disabled; })),
  };
}

async function appObservation(machine: Machine) {
  return invoke(machine, { action: "app_identity", pid: machine.ui.pid, executable: machine.ui.executable, expected_sha256: machine.ui.sha256,
    driver_pid: machine.ui.driverPid, driver_executable: machine.ui.driverExecutable, driver_sha256: machine.ui.driverSha256, webdriver_port: machine.ui.remotePort });
}
async function nativeBinding(machine: Machine, page: NativePage) {
  const identity = identities.get(machine); assert(identity?.identity && identity.authenticated);
  const native = await page.evaluate(async machineId => {
    const host = window as unknown as { __TAURI_INTERNALS__?: { invoke: (name: string, args?: object) => Promise<unknown> } };
    const ipc = host.__TAURI_INTERNALS__;
    if (!ipc || typeof ipc.invoke !== "function") throw new Error("Actual native Tauri main-webview IPC is required, not browser-mode mocks.");
    const machines = await ipc.invoke("client_machines") as { machine: { id: string; label: string; transport: { kind: string } }; state: { state: string; server?: { server_id: string; os: string; arch: string }; session?: { method: string } } }[];
    return { machine: machines.find(view => view.machine.id === machineId), mesh: await ipc.invoke("mesh_status") as { instance_id: string } };
  }, machine.ui.machineId);
  assert(native.machine?.state.state === "connected" && native.machine.state.server && native.machine.state.session);
  assert.equal(native.machine.machine.transport.kind, "local", "Each mounted controller must use its own contained local socket, not another Fleet machine.");
  assert.equal(native.machine.state.server.server_id, identity.identity.server_id);
  assert.equal(native.machine.state.server.os, identity.authenticated.server.os);
  assert.equal(native.machine.state.server.arch, identity.authenticated.server.arch);
  assert.equal(native.machine.state.session.method, identity.authenticated.session.method);
  assert.equal(native.mesh.instance_id, initial[manifest.machines.indexOf(machine)].mesh?.instance_id);
  evidence.push({ at: new Date().toISOString(), host: machine.ssh, nativeBinding: native });
  return native.machine.machine.label;
}
async function recheckMounted(machine: Machine) {
  const ui = mounted.get(machine); assert(ui);
  const app = await appObservation(machine);
  assert.deepEqual(app.app_identity, ui.app.app_identity, "Disposable app PID/executable/profile must not change under the mounted session.");
  assert.deepEqual(app.native_driver, ui.app.native_driver);
  const current = await invoke(machine, { action: "identity" });
  assert(current.identity && current.authenticated);
  assert.equal(current.identity.server_id, identities.get(machine)?.identity?.server_id);
  assert.equal(current.identity.process.executable_sha256, machine.packagedSha256);
  identities.set(machine, current);
  const label = await nativeBinding(machine, ui.page);
  assert.equal(await ui.page.evaluate(() => localStorage.getItem("noli.settings.target")), machine.ui.machineId, "Mounted Settings selected controller changed.");
  await ui.page.getByRole("button", { name: `Machine: ${label}`, exact: true }).waitFor({ state: "visible" });
}
async function attach(machine: Machine) {
  const url = new URL(machine.ui.endpoint);
  assert(url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname) && !url.username && !url.password && !url.search && !url.hash, "Forward the prepared native WebDriver locally.");
  const os = identities.get(machine)?.authenticated?.server.os;
  assert(os !== "macos" || machine.ui.provider === "crabnebula" && process.env.NOLI_NATIVE_MACOS_WEBDRIVER === "1",
    "Missing macOS native control transport. Stock tauri-driver cannot drive WKWebView. No Accessibility permission or paid provider is requested by this script. Supply separately authorized real native controls; renderer/CDP cannot satisfy this gate.");
  const app = await appObservation(machine); assert(app.app_identity && app.native_driver);
  const page = new NativePage(machine);
  assert.equal((await page.command<string[]>("GET", "/window/handles")).length, 1, "Use one actual native main window in the disposable session.");
  const label = await nativeBinding(machine, page);
  await page.evaluate(() => {
    const observations = window as unknown as { __noliCoordErrors: string[] };
    observations.__noliCoordErrors = [];
    window.addEventListener("error", event => observations.__noliCoordErrors.push(event.message));
    window.addEventListener("unhandledrejection", event => observations.__noliCoordErrors.push(String(event.reason)));
  });
  mounted.set(machine, { page, failures: [], app });
  const settings = page.getByRole("button", { name: "Settings", exact: true });
  if (!await settings.evaluate(element => element.getAttribute("aria-pressed") === "true")) await settings.click();
  await page.getByRole("button", { name: "Noli Forge", exact: true }).click();
  const picker = new NativeLocator(page, [{ css: "button.trigger[aria-label^='Machine: ']" }]);
  await picker.click();
  const choices = await page.evaluate(label => [...document.querySelectorAll('button[role="menuitemradio"]')].filter(button => button.querySelector("strong")?.textContent?.trim() === label), label) as unknown as ElementRef[];
  assert.equal(choices.length, 1, "Actual native machine label must identify one mounted scope choice.");
  await page.command("POST", `/element/${choices[0][elementKey]}/click`, {});
  await recheckMounted(machine);
  const pane = page.getByRole("region", { name: "Repository coordinator", exact: true });
  await pane.waitFor({ state: "visible" });
  if (!await pane.locator("details").evaluate(element => (element as HTMLDetailsElement).open)) await pane.locator("summary").click();
  await pane.getByLabel("Repository", { exact: true }).selectOption(repositoryKey(repository));
  // The supported product window minimum is 760. The donor's 390px check is
  // retained separately in renderer-only mode, never as native-window proof.
  const layout = await page.setWindowSize({ width: 760, height: 844 });
  assert.equal(await pane.evaluate(element => element.scrollWidth > element.clientWidth + 1), false, "Actual native Settings must fit its supported minimum window.");
  evidence.push({ at: new Date().toISOString(), host: machine.ssh, nativeMinimumWindowPreflight: layout });
}
async function mountedDomain(machine: Machine, selection: TaskCoordinatorSelection, phase: string) {
  const ui = mounted.get(machine); assert(ui);
  await recheckMounted(machine);
  const pane = ui.page.getByRole("region", { name: "Repository coordinator", exact: true });
  await pane.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(pane.getByRole("status").filter({ hasText: "Checking known domains" })).toHaveCount(0);
  await expect(pane.getByRole("alert")).toHaveCount(0);
  const domain = pane.getByRole("article", { name: `Coordination domain ${selection.name}`, exact: true });
  await expect(domain).toContainText(selection.domain_id);
  await expect(domain).toContainText(selection.coordinator_id);
  await expect(pane).toContainText(`Coordinator: ${selection.name}`);
  const layout = await ui.page.setWindowSize({ width: 760, height: 844 });
  assert.equal(await pane.evaluate(element => element.scrollWidth > element.clientWidth + 1), false, "Mounted native coordinator must fit its supported minimum window.");
  ui.failures = await ui.page.evaluate(() => { const observations = window as unknown as { __noliCoordErrors: string[] }; return observations.__noliCoordErrors; });
  assert.deepEqual(ui.failures, [], "Mounted native scenario emitted a page error.");
  const screenshot = join(screenshots, `${manifest.machines.indexOf(machine)}-${phase}.png`);
  await ui.page.screenshot({ path: screenshot, fullPage: true });
  evidence.push({ at: new Date().toISOString(), host: machine.ssh, mountedPhase: phase, domain: selection, screenshot, layout, paneWidth: await pane.evaluate(element => element.clientWidth), text: await pane.innerText() });
  return { pane, domain, page: ui.page };
}

async function rendererNarrow(machine: Machine) {
  const renderer = machine.renderer; assert(renderer, "Supply a separately authorized disposable renderer profile for --renderer-only.");
  for (const address of [renderer.cdp, renderer.origin]) {
    const url = new URL(address);
    assert(["localhost", "127.0.0.1", "[::1]"].includes(url.hostname) && !url.username && !url.password, "Forward only the disposable renderer locally.");
  }
  const observed = await invoke(machine, { action: "renderer_identity", pid: renderer.pid, executable: renderer.executable, expected_sha256: renderer.sha256, cdp_port: renderer.remotePort });
  assert(observed.renderer_identity && observed.native_proof === false);
  const { chromium } = await import("playwright");
  const browser = await chromium.connectOverCDP(renderer.cdp);
  try {
    const origin = new URL(renderer.origin).origin;
    const pages = browser.contexts().flatMap(context => context.pages()).filter(page => new URL(page.url()).origin === origin);
    assert.equal(pages.length, 1, "Open one actual current frontend on disposable renderer-only Forge Settings, not a copied DOM or injected store.");
    const page = pages[0]; const failures: string[] = [];
    page.on("pageerror", error => failures.push(error.message));
    const pane = page.getByRole("region", { name: "Repository coordinator", exact: true });
    await pane.waitFor({ state: "visible" });
    if (!await pane.locator("details").evaluate(element => (element as HTMLDetailsElement).open)) await pane.locator("summary").click();
    await pane.getByLabel("Repository", { exact: true }).selectOption(repositoryKey(repository));
    await pane.getByLabel("Coordinator name", { exact: true }).waitFor({ state: "visible" });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.emulateMedia({ reducedMotion: "reduce" });
    assert.equal(await page.evaluate(() => window.innerWidth), 390);
    assert.equal(await pane.evaluate(element => element.scrollWidth > element.clientWidth + 1), false, "Renderer-only coordinator must fit the donor's 390px narrow pane.");
    assert.deepEqual(failures, []);
    const screenshot = join(screenshots, `${manifest.machines.indexOf(machine)}-renderer-only-390.png`);
    const file = await open(screenshot, constants.O_CREAT | constants.O_EXCL | constants.O_WRONLY | constants.O_NOFOLLOW, 0o600);
    try { await file.writeFile(await page.screenshot({ fullPage: true })); } finally { await file.close(); }
    evidence.push({ at: new Date().toISOString(), host: machine.ssh, rendererOnly: true, nativeProof: false, viewport: { width: 390, height: 844 },
      observedBrowser: observed.renderer_identity, screenshot, paneWidth: await pane.evaluate(element => element.clientWidth), text: await pane.innerText() });
    const current = await invoke(machine, { action: "renderer_identity", pid: renderer.pid, executable: renderer.executable, expected_sha256: renderer.sha256, cdp_port: renderer.remotePort });
    assert.deepEqual(current.renderer_identity, observed.renderer_identity, "Disposable browser identity changed during renderer observation.");
  } finally { await browser.close(); }
}
const evidence: unknown[] = [];
const quote = (value: string) => `'${value.replaceAll("'", "'\\''")}'`;

async function invoke(machine: Machine, action: object): Promise<Reply> {
  assert.match(machine.ssh, /^[a-zA-Z0-9_.@-]+$/, "Use a configured SSH host, not shell text.");
  assert(machine.root.endsWith(`/noli-task-coordination-${manifest.runId}`));
  const remote = [machine.driver, "--root", machine.root, "--run-id", manifest.runId, "--packaged-server", machine.packagedServer, "--packaged-sha256", machine.packagedSha256,
    "--package-archive", machine.packageArchive, "--package-member", machine.packageMember, "--package-sha256", machine.packageSha256].map(quote).join(" ");
  const process = Bun.spawn(["ssh", "-o", "BatchMode=yes", machine.ssh, remote], { stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  process.stdin.write(JSON.stringify(action)); process.stdin.end();
  const [stdout, stderr, exit] = await Promise.all([new Response(process.stdout).text(), new Response(process.stderr).text(), process.exited]);
  assert.equal(exit, 0, `Driver failed on ${machine.ssh}: ${stderr}`);
  const reply = JSON.parse(stdout) as Reply;
  evidence.push({ at: new Date().toISOString(), host: machine.ssh, action, reply });
  await persist();
  return reply;
}
async function rpc(machine: Machine, command: UiCommand): Promise<UiCommandResult> {
  const reply = await invoke(machine, { action: "request", command });
  assert(reply.ok && reply.result, reply.error?.message ?? "Missing RPC result");
  assert.equal(reply.result.command, command.command);
  return reply.result;
}
async function coordination(machine: Machine, request: TaskCoordinationRequest): Promise<TaskCoordinationResponse> {
  const response = await rpc(machine, { command: "tasks.coordination", request });
  assert(response.command === "tasks.coordination"); return response.result;
}
const [a, b] = manifest.machines;
const packages = await Promise.all(manifest.machines.map(machine => invoke(machine, { action: "identity" })));
for (let index = 0; index < packages.length; index++) {
  const observed = packages[index]; const machine = manifest.machines[index];
  assert(observed.identity && observed.authenticated);
  assert.equal(observed.identity.process.executable_sha256, machine.packagedSha256);
  assert.equal(observed.identity.package_sha256, machine.packageSha256);
  assert.equal(observed.identity.server_id, observed.authenticated.server.server_id);
  identities.set(machine, observed);
}
const initial = await Promise.all(manifest.machines.map(machine => invoke(machine, { action: "mesh_status" })));
assert.deepEqual(packages.map(value => `${value.authenticated?.server.os}/${value.authenticated?.server.arch}`).sort(), ["linux/x86_64", "macos/aarch64"], "Qualify both actual packaged server platforms, not the driver's platform.");
for (let index = 0; index < 2; index++) {
  const current = initial[index].mesh; const peer = initial[1 - index].mesh;
  assert(current && peer && current.state === "online" && peer.state === "online");
  assert.notEqual(current.instance_id, peer.instance_id);
  assert(current.servers.some(server => server.instance_id === peer.instance_id), "Pair both directions for verified stop.");
}
const repository: ForgeRepositoryRef = { origin: a.start.issue.origin, id: a.start.issue.repository };
assert.deepEqual(repository, { origin: b.start.issue.origin, id: b.start.issue.repository });
assert.equal(a.start.role, "writer"); assert.equal(b.start.role, "writer");
for (const machine of manifest.machines) {
  assert.deepEqual(repository, { origin: machine.probeStart.issue.origin, id: machine.probeStart.issue.repository });
  assert.notDeepEqual(machine.probeStart.issue.resource, machine.start.issue.resource, "The denial probe must start a different issue, not resume a prior writer.");
  assert.equal(machine.probeStart.role, "writer");
  assert.match(machine.packagedSha256, /^[a-f0-9]{64}$/, "Capture the actual packaged-server digest before authorizing a restart.");
  assert(machine.start.settings.model && machine.probeStart.settings.model, "Use explicit native models from the prepared official runtime inputs, not a fixture producer.");
}
if (rendererOnly) {
  // Preserve the donor narrow rendering check independently. This route never
  // runs task/settings/Mesh mutations or emits the native fleet success token.
  await Promise.all(manifest.machines.map(rendererNarrow));
  await persist(true); await evidenceFile.close();
  console.log("TASK_COORDINATION_RENDERER_NARROW_ONLY_OK 390px frontend layout; not native packaged interactive acceptance");
  process.exit(0);
}
// Authenticate and select both actual disposable native controllers before any
// task/preference/Mesh mutation. Missing tooling must not run half a saga.
await Promise.all(manifest.machines.map(attach));

async function select(machine: Machine, selection: TaskCoordinatorSelection, scope: "fleet" | "this_machine") {
  const preferences = await rpc(machine, { command: "preferences.get" }); assert(preferences.command === "preferences.get");
  await rpc(machine, { command: "preferences.apply", request: { expected: preferences.result.revision, scope,
    edits: [{ key: { field: "task_coordinator", repository }, change: { mode: "set", value: { field: "task_coordinator", value: selection } } }] } });
}
async function status(machine: Machine, selection: TaskCoordinatorSelection): Promise<TaskCoordinationStatus> {
  const value = await coordination(machine, { type: "status", repository, selection });
  assert(value.type === "status"); return value.value;
}
async function stopWriter(machine: Machine, selection: TaskCoordinatorSelection) {
  const value = await status(machine, selection);
  assert(value.writer, "Expected a durable writer to stop; absence is not a verified-stop proof.");
  const response = await coordination(machine, { type: "stop_writer", repository, selection, attempt_id: value.writer.association.attempt_id, expected_revision: value.writer.admission.revision });
  assert(response.type === "status" && response.value.writer === null, "A stop must be verified by the owning runtime.");
}
async function compensateReserved(machine: Machine) {
  for (const request of [machine.start, machine.probeStart]) {
    const response = await rpc(machine, { command: "tasks.list", project_id: request.project_id, issue: request.issue });
    assert(response.command === "tasks.list");
    for (const attempt of response.result) if (attempt.phase === "reserved") {
      assert.equal(attempt.branch_created, false); assert.equal(attempt.worktree_created, false); assert.equal(attempt.thread_created, false);
      await rpc(machine, { command: "tasks.compensate", project_id: request.project_id, attempt_id: attempt.association.attempt_id });
    }
  }
}
async function assertDeniedReservation(machine: Machine, request: TaskStartRequest) {
  const response = await rpc(machine, { command: "tasks.list", project_id: request.project_id, issue: request.issue });
  assert(response.command === "tasks.list");
  const held = response.result.filter(attempt => attempt.phase !== "compensated");
  assert.equal(held.length, 1, "Denial must retain one canonical reserved attempt for explicit compensation.");
  assert.equal(held[0].phase, "reserved");
  for (const field of ["branch_created", "worktree_created", "thread_created", "seed_created"] as const) assert.equal(held[0][field], false, `Denied delegated Start performed ${field}`);
}

const created = await coordination(a, { type: "create", repository, request_id: crypto.randomUUID(), name: "Fleet qualification A", creation: { mode: "initial" } });
assert(created.type === "status"); const old = created.value.domain.selection;
await select(a, old, "fleet");
// This bounded harness observation is not a product transport or redial loop.
const deadline = Date.now() + 30_000;
for (;;) {
  const preferences = await rpc(b, { command: "preferences.get" }); assert(preferences.command === "preferences.get");
  const entry = preferences.result.entries.find(value => value.key.field === "task_coordinator" && repositoryKey(value.key.repository) === repositoryKey(repository));
  if (entry?.effective.field === "task_coordinator" && entry.effective.value?.domain_id === old.domain_id) break;
  assert(Date.now() < deadline, "Change-driven Fleet settings did not arrive on B.");
  await Bun.sleep(100);
}
const raced = await Promise.all(manifest.machines.map(machine => invoke(machine, { action: "request", command: { command: "tasks.start", request: machine.start } })));
assert.equal(raced.filter(reply => reply.ok).length, 1, "Exactly one reachable controller gets default admission.");
const winnerIndex = raced.findIndex(reply => reply.ok);
const winningResult = raced[winnerIndex].result;
assert(winningResult?.command === "tasks.start");
assert.equal(winningResult.result.phase, "active", "The winner must complete the actual native Start consumer.");
assert.equal(winningResult.result.seed_created, true);
const winningStatus = await status(a, old);
assert.equal(winningStatus.writer?.association.attempt_id, winningResult.result.association.attempt_id);
assert.equal(winningStatus.writer?.controller_id, initial[winnerIndex].mesh?.instance_id);
const activeUi = await mountedDomain(a, old, "single-writer");
await expect(activeUi.domain).toContainText(winningResult.result.association.attempt_id);
await activeUi.pane.getByLabel("Coordinator name", { exact: true }).fill("Blocked takeover probe");
await expect(activeUi.pane.getByRole("button", { name: "Take over after verified stop", exact: true })).toBeDisabled();
await expect(activeUi.pane.getByRole("button", { name: "Use local-only admission", exact: true })).toBeDisabled();
await expect(activeUi.pane.getByRole("button", { name: "Create separate domain", exact: true })).toBeDisabled();
const premature = await invoke(a, { action: "request", command: { command: "tasks.coordination", request: { type: "create", repository, request_id: crypto.randomUUID(), name: "Premature takeover", creation: { mode: "takeover", predecessor: old } } } });
assert.equal(premature.ok, false, "A writer or live admissions block takeover.");
await stopWriter(a, old);
await Promise.all(manifest.machines.map(compensateReserved));

await invoke(a, { action: "disconnect" });
const unreachable = await invoke(b, { action: "request", command: { command: "tasks.start", request: b.probeStart } });
assert.equal(unreachable.ok, false, "Unreachable coordinator must not admit delegated work.");
assert(["peer.unreachable", "peer.outcome_unknown", "peer.request_failed", "task.coordinator_unreachable"].includes(unreachable.error?.code ?? ""), "An unrelated input/model failure is not coordinator-denial evidence.");
await assertDeniedReservation(b, b.probeStart);
const deniedUi = await mountedDomain(b, old, "unreachable-denial");
await expect(deniedUi.pane).toContainText("No delegated default admission.");
await expect(deniedUi.pane.getByRole("button", { name: "Take over after verified stop", exact: true })).toBeDisabled();
await deniedUi.pane.getByLabel("Coordinator name", { exact: true }).fill("Explicit partition domain B");
await expect(deniedUi.pane.getByRole("button", { name: "Create separate domain", exact: true })).toBeDisabled();
await deniedUi.pane.getByRole("checkbox", { name: "The old domain may keep running. Create a separate domain.", exact: true }).check();
await expect(deniedUi.pane.getByRole("button", { name: "Create separate domain", exact: true })).toBeEnabled();
assert.equal((await status(a, old)).writer, null, "The denied controller must not create a coordinator writer.");
await compensateReserved(b);
const separate = await coordination(b, { type: "create", repository, request_id: crypto.randomUUID(), name: "Explicit partition domain B", creation: { mode: "separate", predecessor: old, acknowledge_overlap: true } });
assert(separate.type === "status"); const other = separate.value.domain.selection;
await select(b, other, "this_machine");
await Promise.all(manifest.machines.map(machine => rpc(machine, { command: "tasks.start", request: machine.start })));
assert((await status(a, old)).writer && (await status(b, other)).writer, "Separate domains must retain both attempts, not one owner.");
const duringPartition = await coordination(b, { type: "inspect", repository });
assert(duringPartition.type === "snapshot");
assert(duringPartition.value.domains.some(value => value.status.domain.selection.domain_id === other.domain_id && value.status.writer));
assert(duringPartition.value.unavailable_domains.some(value => value.domain_id === old.domain_id), "The partitioned predecessor must stay visible.");
const partitionUi = await mountedDomain(b, other, "separate-domains");
await expect(partitionUi.pane.locator('p.warning[role="status"]')).toHaveCount(1);
await expect(partitionUi.domain).toContainText("Separate from");
await expect(partitionUi.pane).toContainText(old.domain_id);
await invoke(a, { action: "reconnect" });

const beforeStop = await status(a, old);
await coordination(a, { type: "stop_admissions", repository, selection: old, expected_revision: beforeStop.domain.revision });
const stoppedUi = await mountedDomain(a, old, "admissions-stopped");
await expect(stoppedUi.domain.getByRole("button", { name: "Stop admissions", exact: true })).toBeDisabled();
await invoke(a, { action: "restart", packaged_server: a.packagedServer, expected_sha256: a.packagedSha256 });
const restarted = await status(a, old);
assert(restarted.domain.stopped_ms !== null && restarted.writer, "Restart must retain the stop and outstanding writer.");
const deniedAfterRestart = await invoke(a, { action: "request", command: { command: "tasks.start", request: a.probeStart } });
assert.equal(deniedAfterRestart.ok, false);
assert.equal(deniedAfterRestart.error?.code, "task_coordination", "An unrelated input/model failure is not retained-stop evidence.");
await assertDeniedReservation(a, a.probeStart);
const restartUi = await mountedDomain(a, old, "packaged-restart");
await expect(restartUi.domain).toContainText(restarted.writer.association.attempt_id);
await expect(restartUi.domain.getByRole("button", { name: "Stop admissions", exact: true })).toBeDisabled();
await stopWriter(a, old);
await stopWriter(b, other);
const otherStatus = await status(b, other);
await coordination(b, { type: "stop_admissions", repository, selection: other, expected_revision: otherStatus.domain.revision });
await select(b, old, "this_machine");
const takeover = await coordination(b, { type: "create", repository, request_id: crypto.randomUUID(), name: "Verified successor B", creation: { mode: "takeover", predecessor: old } });
assert(takeover.type === "status" && takeover.value.domain.transition === "verified_stop");
assert.notEqual(takeover.value.domain.selection.domain_id, old.domain_id);
await select(b, takeover.value.domain.selection, "this_machine");
await compensateReserved(b);
await rpc(b, { command: "tasks.start", request: b.start });
await stopWriter(b, takeover.value.domain.selection);
const successorUi = await mountedDomain(b, takeover.value.domain.selection, "verified-successor");
await expect(successorUi.domain).toContainText("Verified stop of");
await successorUi.pane.getByLabel("Coordinator name", { exact: true }).fill("Stopped successor probe");
await expect(successorUi.pane.getByRole("button", { name: "Take over after verified stop", exact: true })).toBeDisabled();
await recheckMounted(b);
await successorUi.domain.getByRole("button", { name: "Stop admissions", exact: true }).focus();
await successorUi.page.keyboard.press("Enter");
await expect(successorUi.domain.getByRole("button", { name: "Stop admissions", exact: true })).toBeDisabled();
await expect(successorUi.pane.getByRole("button", { name: "Take over after verified stop", exact: true })).toBeEnabled();
const finished = await status(b, takeover.value.domain.selection);
assert(finished.domain.stopped_ms !== null && finished.writer === null, "Keyboard activation must reach native Stop admissions, with verified writer exit retained.");
await persist(true);
await evidenceFile.close();
console.log("TASK_COORDINATION_TWO_MACHINE_PACKAGED_OK reachable single writer; unreachable denial; visible separate domains; real stop; packaged restart; verified successor; mounted controls");
