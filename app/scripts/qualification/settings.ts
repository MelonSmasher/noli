#!/usr/bin/env bun
// Run against a local Vite renderer: bun app/scripts/qualification/settings.ts http://127.0.0.1:4179
import assert from "node:assert/strict";
import { chromium } from "playwright";

const url = new URL(process.argv[2] ?? "http://127.0.0.1:4179");
declare global {
  interface Window {
    __settingsTest: { calls: { machine: string; op: string; reconnect_account?: string; sync?: string }[]; opens: string[]; hold: boolean; rejected: boolean; grantsFail: boolean; reject: (() => void) | null; releaseRemoteInfo: () => void; setRemoteConnected: (connected: boolean) => Promise<void> };
  }
}
assert.equal(url.hostname, "127.0.0.1", "Use a disposable loopback renderer");
const ipc = await Bun.file(new URL("../background-profile/ipc.js", import.meta.url)).text();
const background = await Bun.file(new URL("../background-profile/background.js", import.meta.url)).text();
const hooks = String.raw`
(() => {
  const primary = "claude-sonnet-4";
  const fallback = "noli-openai/gpt-fixture";
  const account = (id, label, provider, order, synced, status) => ({ id, label, provider, provider_label: provider === "anthropic" ? "Anthropic" : "OpenAI", order, synced, status, kind: "subscription", enabled: true, models: 1, quota: [], weight: 1 });
  const studio = account("studio", "Studio subscription", "anthropic", 0, {kind:"everywhere"}, {status:"ready"});
  const team = account("team", "Team subscription", "anthropic", 2, {kind:"everywhere"}, {status:"needs_sign_in"});
  const openai = account("openai", "OpenAI subscription", "open_ai", 1, {kind:"everywhere"}, {status:"ready"});
  const build = account("build", "Build subscription", "open_ai", 3, {kind:"this_machine_only"}, {status:"ready"});
  const accounts = {local: [studio, openai, team], "remote-perf": [build, {...team, synced:{kind:"from_machine", name:"This Mac"}}]};
  const base = {
    accounts: {}, models: {}, roles: {default:{primary, effort:null, fallbacks:[fallback]}, commit:{primary:fallback, effort:null, fallbacks:[]}}, schedule:"your_order",
    keep_conversations_together: true, patience: {max_wait_ms:0}, switch_back: "immediate",
    switch_models_when: { limit_reached: true, unavailable: true, overloaded: false },
  };
  const docs = new Map();
  const probe = window.__settingsTest = { calls: [], opens: [], hold: false, rejected: false, grantsFail: false, reject: null };
  const backend = window.__noliPerf.backend;
  const invoke = window.__TAURI_INTERNALS__.invoke;
  const remoteInfo = Promise.withResolvers();
  probe.releaseRemoteInfo = remoteInfo.resolve;
  probe.setRemoteConnected = async connected => {
    const machines = await invoke("client_machines");
    await invoke("plugin:event|emit", {event:"noli://machines", payload:machines.map(view => view.machine.id === "remote-perf" && !connected ? {...view, state:{state:"reconnecting", reason:"Fixture connection flap"}} : view)});
  };
  window.__TAURI_INTERNALS__.invoke = async (cmd, args = {}) => {
    const machine = args.machineId;
    if (cmd === "client_open" && machine === "remote-perf" && args.stream.stream === "server") await remoteInfo.promise;
    if (cmd === "client_open" && args.stream.stream === "gateway") {
      const id = await invoke(cmd, args);
      probe.opens.push(machine);
      setTimeout(() => backend.emitItems(id, [{stream:"gateway",item:{kind:"accounts",value: structuredClone(accounts[machine])}}]), 0);
      return id;
    }
    const request = args.call?.command?.request;
    if (cmd !== "client_call" || args.call.command.command !== "gateway" || !request) return invoke(cmd, args);
    const {op, scope} = request;
    if (op.startsWith("usage.")) return invoke(cmd, args);
    probe.calls.push({machine, ...request});
    const key = scope?.scope === "fleet" ? "fleet" : machine;
    if (scope && !docs.has(key)) docs.set(key, {scope, policy: structuredClone(base), fleet_policy: structuredClone(base), conflicts:[], overrides:[], revision:1, preview:[]});
    if (scope && key !== "fleet") docs.get(key).fleet_policy = structuredClone(docs.get("fleet").policy);
    const doc = docs.get(key);
    const reply = result => ({command:"gateway",result:{op,result:structuredClone(result)}});
    switch (op) {
      case "policy.get": return reply(doc);
      case "policy.set": {
        if (probe.hold) {
          const {promise, resolve} = Promise.withResolvers();
          probe.reject = resolve;
          await promise;
          probe.rejected = true;
          throw {code:"fixture.rejected", kind:"conflict", message:"Rejected old scope"};
        }
        if (request.expected !== doc.revision) throw new Error("Unexpected policy revision");
        const parts = request.edit.field.split("/");
        const field = parts.pop();
        let node = doc.policy;
        for (const part of parts) node = node[part] ??= {};
        if (request.edit.action === "set") node[field] = request.edit.value;
        else if (request.edit.action === "inherit" && parts[0] === "roles") node[field] = structuredClone(doc.fleet_policy.roles[field]);
        else delete node[field];
        if (scope.scope === "this_machine") {
          doc.overrides = doc.overrides.filter(item => item.field !== "/" + request.edit.field);
          if (request.edit.action === "set") doc.overrides.push({ field:"/" + request.edit.field, machine_label:machine });
        }
        doc.revision++;
        return reply(doc);
      }
      case "catalog.list": {
        const row = (account, id, name, reason = null) => ({id,name,provider_label:account.provider_label,accounts:1,context:200000,enabled:true,modalities:[],reasoning_levels:[],stale:false,sources:[{account_id:account.id,label:account.label,provider:account.provider,enabled:true,available:!reason,unavailable_reason:reason}]});
        return reply(machine === "local" ? [row(team, primary, "Claude Fixture", team.status.status === "ready" ? null : "Sign-in required"), row(openai, fallback, "GPT Fixture"), ...Array.from({length:45}, (_, index) => row(studio, "noli-anthropic/extra-"+index,"Extra "+index))] : [row(build, fallback, "Build GPT")]);
      }
      case "fleet.grants": {
        if (probe.grantsFail) throw {code:"fixture.denied", kind:"permission", message:"Grant read denied"};
        return reply([{peer:"peer-build",machine_label:"Build peer",online:false,domains:["gateway.secrets"]},{peer:"peer-other",machine_label:"Unrelated peer",online:true,domains:["settings"]}]);
      }
      case "login.providers": return reply([{provider:"claude",method:{method:"native"}},{provider:"codex",method:{method:"native"}}]);
      case "login.start": {
        if (machine === "remote-perf" && request.provider === "codex" && request.sync === "this_machine" && request.reconnect_account === null) {
          return reply({login_id:"remote-login",provider_label:"Codex",phase:{phase:"open_browser",url:"http://127.0.0.1/fixture-sign-in",accepts_input:true}});
        }
        if (machine !== "local" || request.reconnect_account !== team.id || request.sync !== "fleet") throw new Error("Reconnect moved account or changed its credential access");
        team.status = {status:"ready"};
        for (const [id, stream] of backend.streams) if (stream.machineId === machine && stream.request.stream === "gateway") backend.emitItems(id, [{stream:"gateway",item:{kind:"accounts",value:structuredClone(accounts[machine])}}]);
        return reply({login_id:"synthetic-login",provider_label:"Claude Code",phase:{phase:"done",account:team,models:1}});
      }
      case "login.cancel": return reply(null);
      default: throw new Error("Unimplemented synthetic gateway call: " + op);
    }
  };
})();`;

const contrastTheme = [{ id:"fixture.high-contrast", name:"Qualification contrast", publisher:"Fixture", version:"1.0.0", variants:[{label:"Contrast", appearance:"dark", colors:{"editor.background":"#000000", "editor.foreground":"#ffffff", "focusBorder":"#00ffff"}}] }];

const browser = await chromium.launch({ executablePath: process.env.CHROMIUM ?? Bun.which("chromium") ?? undefined });
try {
  const context = await browser.newContext({ viewport: { width: 1240, height: 780 }, colorScheme:"dark" });
  await context.route("**/*", async route => {
    if (new URL(route.request().url()).origin !== url.origin) return route.abort();
    // Use Playwright's request client for fixture assets; Chromium can abort
    // even loopback module fetches when the host's network interfaces change.
    await route.fulfill({ response: await route.fetch({ maxRedirects: 0 }) });
  });
  await context.addInitScript({ content: `window.__NOLI_FIXTURE__ = {replies:1,older:1,remoteCatalogs:{}}; localStorage.setItem("noli.settings.target","local"); localStorage.setItem("noli.themes",${JSON.stringify(JSON.stringify(contrastTheme))});\n${ipc}\n${background}\n${hooks}` });
  const page = await context.newPage();
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("console", message => { if (message.type() === "error") console.error(message.text()); });
  await page.goto(url.href);
  await page.locator('.app-nav [data-view="settings"]').first().click().catch(async error => {
    console.error({ errors, page: (await page.locator("body").innerText()).slice(0, 400) });
    throw error;
  });
  const nav = (id: string) => page.locator(`[data-section="${id}"]`);
  const chooseScope = async (name: RegExp) => {
    await page.getByRole("button", { name: /^Machine:/ }).click();
    await page.getByRole("menuitemradio", { name }).click();
  };
  await nav("provider_accounts").click();
  const team = page.getByTestId("settings-account").filter({ hasText: "Team subscription" });
  await team.waitFor();
  assert((await page.locator("#models-accounts").boundingBox())!.y < 400, "Provider directory must start in the first viewport");
  assert.equal(await page.locator("h1").count(), 1);
  assert.equal(await page.getByRole("button", {name: /Use .* earlier/}).count(), 0);
  const opens = await page.evaluate(() => window.__settingsTest.opens.length);
  await page.getByRole("button", {name:"Models",exact:true}).click();
  await page.getByTestId("provider-model").first().waitFor();
  assert.equal(await page.getByTestId("provider-model").count(), 30);
  assert.equal(await page.evaluate(() => window.__settingsTest.opens.length), opens, "Sub-view switch reopened gateway streams");
  const row = page.getByTestId("provider-model").filter({hasText:"Claude Fixture"});
  await row.locator("summary").first().click();
  await row.getByText("Device picker", {exact:true}).click();
  const visibility = row.getByRole("switch", {name:"Show Claude Fixture in the device picker"});
  assert(await visibility.isDisabled(), "Picker visibility must wait for the cold remote catalog snapshot");
  await page.evaluate(() => window.__settingsTest.releaseRemoteInfo());
  await chooseScope(/Remote Linux/);
  if (await row.getAttribute("open") === null) await row.locator("summary").first().click();
  if (await row.locator(".picker").getAttribute("open") === null) await row.getByText("Device picker", {exact:true}).click();
  const writes = () => page.evaluate(() => window.__settingsTest.calls.filter(call => call.op === "policy.set").length);
  const beforePicker = await writes();
  await visibility.uncheck();
  await row.getByText("Hidden from picker", {exact:true}).waitFor();
  assert.equal(await writes(), beforePicker);
  assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem("noli.models")!).hidden.default), ["anthropic/claude-sonnet-4"]);
  await chooseScope(/All machines/);
  await page.getByRole("button", {name:"Accounts",exact:true}).click();
  await team.getByRole("button", {name: /#3 overall/}).click();
  await page.getByRole("button", {name: "Use Team subscription earlier"}).click();
  await page.waitForFunction(() => document.querySelectorAll('[aria-label="Account order"] li')[1]?.textContent?.includes("Team subscription"));
  await nav("provider_accounts").click();
  await team.getByRole("button", {name: /#2 overall/}).waitFor();
  await page.getByRole("tab", {name: /^OpenAI/}).click();
  const build = page.getByTestId("settings-account").filter({hasText:"Build subscription"});
  await build.waitFor();
  assert(await build.getByRole("spinbutton").isDisabled(), "Fleet cannot change a machine-only account's plan cost");
  await page.getByRole("tab", {name: /^Anthropic/}).click();
  await page.getByRole("button", {name:"Add account",exact:true}).click();
  const dialog = page.getByRole("dialog");
  await dialog.waitFor();
  const machines = dialog.locator("select").first();
  assert.equal(await machines.inputValue(), "");
  await machines.selectOption("remote-perf");
  await dialog.getByRole("radio", {name:"Share with authorized peers"}).check();
  await dialog.getByText(/Build peer/).waitFor();
  assert.equal(await dialog.getByText(/Unrelated peer/).count(), 0);
  await page.evaluate(() => { window.__settingsTest.grantsFail = true; });
  await machines.selectOption("local");
  await dialog.getByText(/Cannot verify credential recipients/).waitFor();
  assert(await dialog.getByRole("radio", {name:"Share with authorized peers"}).isDisabled());
  assert(await dialog.getByRole("radio", {name:"This Mac only"}).isChecked());
  await page.evaluate(() => { window.__settingsTest.grantsFail = false; });
  await machines.selectOption("remote-perf");
  await dialog.getByRole("button", {name:/^Codex/}).click();
  await dialog.getByRole("heading", {name:"Continue in your browser"}).waitFor();
  const code = dialog.getByRole("textbox", {name:"Authorization code"});
  await code.fill("fixture-code");
  await page.evaluate(() => window.__settingsTest.setRemoteConnected(false));
  await page.locator(".scope").getByText("1 of 2 connected", {exact:true}).waitFor({state:"attached"});
  assert.equal(await code.inputValue(), "fixture-code");
  assert(await dialog.getByRole("button", {name:"Submit authorization code"}).isDisabled());
  const remoteOpCount = (op: string) => page.evaluate(op => window.__settingsTest.calls.filter(call => call.machine === "remote-perf" && call.op === op).length, op);
  const grantCount = await remoteOpCount("fleet.grants");
  await page.evaluate(() => window.__settingsTest.setRemoteConnected(true));
  await page.waitForFunction(count => window.__settingsTest.calls.filter(call => call.machine === "remote-perf" && call.op === "fleet.grants").length > count, grantCount);
  assert.equal(await code.inputValue(), "fixture-code");
  assert(await dialog.getByRole("button", {name:"Submit authorization code"}).isEnabled());
  assert.equal(await remoteOpCount("login.cancel"), 0);
  await page.keyboard.press("Escape");
  await dialog.waitFor({state:"hidden"});
  await nav("models").click();
  await page.getByRole("button", {name:"Roles",exact:true}).click();
  const repair = page.getByRole("button", {name:"Review Team subscription sign-in"});
  await repair.click();
  await page.getByRole("button", {name:"Back to Main route"}).click();
  await page.waitForFunction(() => document.activeElement?.textContent?.includes("Review Team subscription sign-in"));
  await repair.click();
  await team.getByRole("button", {name:"Reconnect", exact:true}).click();
  await dialog.getByRole("button", {name:/^Claude Code/}).click();
  await dialog.getByRole("heading", {name:"Connected"}).waitFor();
  await dialog.getByRole("button", {name:"Done"}).click();
  await page.getByRole("button", {name:"Back to Main route"}).click();
  await page.waitForFunction(() => document.activeElement?.textContent === "Edit route");
  assert.equal(await repair.count(), 0);
  await nav("source_control").click();
  assert.equal(await page.getByRole("button", {name:"Edit route"}).count(), 0);
  await page.getByRole("button", {name:"Open commit route"}).click();
  await page.locator("#commit-messages").getByRole("heading", {name:"Commit messages"}).waitFor();
  const commit = page.locator("#commit-messages");
  await chooseScope(/This machine/);
  await commit.getByRole("button", {name:"Edit route"}).click();
  await commit.locator('select[aria-label="Commit messages role model"]').selectOption("claude-sonnet-4");
  await commit.getByText("Machine override", {exact:true}).waitFor();
  await commit.getByRole("button", {name:"Use fleet default"}).click();
  await commit.getByText("Inherits fleet default", {exact:true}).waitFor();
  await chooseScope(/All machines/);
  await page.getByRole("button", {name:"Routing policy",exact:true}).click();
  const polling = page.getByRole("switch", {name:"Background usage polling"});
  await page.evaluate(() => { window.__settingsTest.hold = true; });
  await polling.check();
  await page.waitForFunction(() => !!window.__settingsTest.reject);
  await chooseScope(/Remote Linux/);
  await polling.waitFor();
  await page.evaluate(() => { window.__settingsTest.reject?.(); });
  await page.waitForFunction(() => window.__settingsTest.rejected);
  assert.equal(await polling.isChecked(), false);
  assert.equal(await page.getByText("Rejected old scope").count(), 0);
  assert.equal(await page.evaluate(() => window.__settingsTest.calls.filter(call => call.op === "policy.set").at(-1)?.machine), "local");
  await chooseScope(/All machines/);
  await nav("providers").click();
  const runtimeMachine = page.getByRole("combobox", {name:"Machine", exact:true});
  assert.equal(await runtimeMachine.locator(".styled-select-label").textContent(), "Choose a machine");
  assert.equal(await page.getByRole("button", {name:/^Machine:/}).count(), 0);
  assert.equal(await page.getByText("Save to each connected machine", {exact:true}).count(), 0);
  await runtimeMachine.click();
  await page.getByRole("option", {name:"Remote Linux", exact:true}).click();
  await page.getByText("Oh My Pi on Remote Linux", {exact:true}).waitFor();
  await nav("models").click();
  await chooseScope(/All machines/);
  await nav("provider_accounts").click();
  for (const width of [1240, 390, 320]) {
    await page.setViewportSize({ width, height: width === 1240 ? 780 : 760 });
    assert(await page.locator("main.content").evaluate(el => el.scrollWidth <= el.clientWidth + 1), `Settings overflow at ${width}px`);
    if (width < 640) {
      const family = page.getByLabel("Provider family");
      await family.selectOption("anthropic");
      await page.getByRole("button", {name:"Back to provider picker"}).click();
      assert(await family.evaluate(el => el === document.activeElement));
    }
    if (process.env.SETTINGS_SCREENSHOTS) await page.screenshot({path:`${process.env.SETTINGS_SCREENSHOTS}/providers-${width}.png`});
  }
  await page.setViewportSize({ width:390, height:760 });
  const compactNav = page.getByRole("navigation", {name:"Settings sections"}).getByRole("combobox", {name:/^Settings section/});
  await compactNav.selectOption("tasks");
  await page.getByText("No connected repositories", {exact:true}).waitFor();
  await page.getByRole("button", {name:"Manage repositories"}).click();
  await page.getByRole("heading", {name:"Source control", exact:true}).waitFor();
  await compactNav.selectOption("dictation");
  await page.getByRole("heading", {name:"Microphone & model readiness"}).waitFor();
  await page.getByText("This device", {exact:true}).waitFor();
  await compactNav.selectOption("appearance");
  const preview = page.getByRole("group", {name:"Live appearance preview"});
  await preview.waitFor();
  await page.getByRole("heading", {name:"Machine-owned chat layout"}).waitFor();
  const palette = () => preview.evaluate(el => {
    const sample = getComputedStyle(el), root = getComputedStyle(document.documentElement);
    const values = (style: CSSStyleDeclaration) => ["--bg", "--text", "--accent"].map(key => style.getPropertyValue(key).trim());
    return { preview:values(sample), root:values(root), scheme:root.colorScheme };
  });
  const initial = await palette();
  assert.equal(initial.scheme, "dark");
  assert.deepEqual(initial.preview, initial.root);
  await page.emulateMedia({ colorScheme:"light" });
  await page.waitForFunction(() => getComputedStyle(document.documentElement).colorScheme === "light");
  const light = await palette();
  assert.deepEqual(light.preview, light.root);
  assert.notDeepEqual(light.preview, initial.preview);
  if (process.env.SETTINGS_SCREENSHOTS) await page.screenshot({path:`${process.env.SETTINGS_SCREENSHOTS}/appearance-light-390.png`});
  await page.getByRole("button", {name:"Theme", exact:true}).click();
  await page.getByRole("option", {name:/Qualification contrast/}).click();
  assert.deepEqual(await palette(), { preview:["#000000", "#ffffff", "#00ffff"], root:["#000000", "#ffffff", "#00ffff"], scheme:"dark" });
  assert(await page.locator("main.content").evaluate(el => el.scrollWidth <= el.clientWidth + 1), "Appearance overflow with high contrast theme");
  if (process.env.SETTINGS_SCREENSHOTS) await page.screenshot({path:`${process.env.SETTINGS_SCREENSHOTS}/appearance-contrast-390.png`});
  assert.deepEqual(errors, []);
  console.log("Settings Chromium qualification passed: provider entry, account order, picker ID and isolation, bounded DOM, credential targeting and connection flap, route focus, stale rejection, runtime scope, narrow layout and appearance themes.");
} finally {
  await browser.close();
}
