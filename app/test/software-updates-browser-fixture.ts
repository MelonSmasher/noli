import { emit } from "@tauri-apps/api/event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { createRawSnippet, flushSync, mount } from "svelte";
import type { ServerInfo } from "@melonsmasher/noli-contracts";
import MachinesSettings from "$lib/components/settings/MachinesSettings.svelte";
import SoftwareUpdateNotice from "$lib/components/SoftwareUpdateNotice.svelte";
import type { DesktopUpdateView } from "$lib/desktop-update";
import { store } from "$lib/store.svelte";
import "../src/app.css";
import Layout from "../src/routes/+layout.svelte";
import { desktopOffer, machine, offer } from "./fixtures/software-updates";

const params = new URLSearchParams(location.search);
const studio = machine("studio", "Studio");
const build = machine("build", "Build server");
const unsupported = machine("older", "Older server", []);
const studioSetup = {
  update: offer("omp", "14.1"), bridge_update: offer("bridge", "0.7.5"),
  codex_update: offer("codex-studio", "1.3"), claude_code_update: offer("claude-studio", "1.0", "0.2.16"),
};
const buildSetup = { codex_update: offer("codex-build", "1.3") };
store.machines = [studio, build, unsupported];
store.servers = Object.fromEntries(([[studio, studioSetup], [build, buildSetup], [unsupported, buildSetup]] as const).map(([m, setup]) => {
  const { id } = m.machine;
  const info = { agents: [], hostname: id, os: "linux", arch: "x86_64", omp_setup: structuredClone(setup) } as unknown as ServerInfo;
  return [id, { projects: {}, threads: {}, synced: true, infoReady: true, settingsReady: true, loadingError: null, generation: 1, info }];
}));

let desktop = desktopOffer("0.2.0", !params.has("link"));
const calls: { name: string; args: unknown }[] = [];
const native = Promise.withResolvers<DesktopUpdateView>();
const provider = Promise.withResolvers<unknown>();
const setDesktop = async (view: DesktopUpdateView) => {
  desktop = view;
  await emit("noli://desktop-update", view);
  flushSync();
};
const fixture = {
  calls, setDesktop, desktopOffer, native, provider, store, offer, emit,
  replaceOffer: (id: string, version: string) => {
    const setup = store.servers.studio?.info?.omp_setup;
    if (setup) setup.codex_update = offer(id, version);
    flushSync();
  },
};
Object.assign(window, { updateFixture: fixture });
if (!params.has("web")) Object.assign(window, { isTauri: true });
mockIPC((name, args) => {
  calls.push({ name, args });
  if (name === "desktop_update_state") return desktop;
  if (name === "desktop_update_install") return native.promise;
  if (name === "desktop_update_resolve") return setDesktop({ ...desktop, recovery: null }).then(() => desktop);
  if (name === "client_call") return provider.promise;
  if (name === "links_open") return null;
  if (name === "drafts_shutdown_ready" || name === "drafts_shutdown_complete") return null;
  throw new Error(`Unexpected command: ${name}`);
}, { shouldMockEvents: true });

if (params.has("settings")) mount(MachinesSettings, { target: document.querySelector("main")! });
if (params.has("shutdown")) {
  mount(Layout, { target: document.querySelector("main")!, props: { children: createRawSnippet(() => ({ render: () => "<div></div>" })) } });
}
mount(SoftwareUpdateNotice, { target: document.body });
flushSync();
