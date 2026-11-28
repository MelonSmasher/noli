import { expect, test } from "bun:test";
import { render } from "svelte/server";
import { dataModule, normalizeMarkup, primitiveImports, serverComponent } from "../../../../test/settings-render";

async function machines(features: readonly string[] | undefined, checked = false, omitPairState = false) {
  const empty = { current_version: null, available_version: null, checking: false, updating: false, can_update: false, checked_ms: null, error: null, error_kind: null, phase: null };
  const fixture = { machines: [{ machine: { id: "one", label: "Test machine", hostname: "test", transport: { kind: "local" } }, state: { state: "connected", features } }], servers: { one: { info: { hostname: "test", os: "linux", arch: "x86_64", agents: [], omp_setup: { ...(!omitPairState ? { update: empty, bridge_update: empty } : {}), codex_update: { ...empty, ...(checked ? { checking: true } : {}) }, claude_code_update: { ...empty, ...(checked ? { checking: true } : {}) } } } } }, preferences: {} };
  const store = dataModule(`export const THIS_DEVICE='one';export const store=${JSON.stringify(fixture)};store.isConnected=()=>true;`);
  const api = dataModule("export const clientCall=async()=>({});");
  const format = dataModule("export const relativeTime=()=>'';");
  const sources = dataModule("export const connectionText=()=> 'Connected'; export const connectionTone=()=> 'ok';export const machineIcon=()=> 'server';export const transportText=()=> ''; ");
  const icons = dataModule("export const DEVICE_ICONS=[];export const deviceIcons={set:async()=>{}};export const iconSyncState=()=>null;");
  const icon = await serverComponent(`<script lang="ts">let {name}=$props();</script><i data-icon={name}></i>`);
  const compiled = await serverComponent(new URL("./MachinesSettings.svelte", import.meta.url), [
    ...await primitiveImports(),
    [/['"]\$lib\/store.svelte['"]/g, JSON.stringify(store)],
    [/['"]\$lib\/api['"]/g, JSON.stringify(api)],
    [/['"]\$lib\/format['"]/g, JSON.stringify(format)],
    [/['"]\$lib\/sources['"]/g, JSON.stringify(sources)],
    [/['"]\$lib\/deviceIcons.svelte['"]/g, JSON.stringify(icons)],
    [/['"]\.\.\/Icon.svelte['"]/g, JSON.stringify(icon)],
  ]);
  return normalizeMarkup(render((await import(compiled)).default).body);
}

test("adversarial supported provider updates remain visible before the first check", async () => {
  const html = await machines(["provider_cli_updates@1"]);
  expect(html).toContain('aria-label="Check Codex updates on Test machine"');
  expect(html).toContain('aria-label="Check Claude Code updates on Test machine"');
});

test.each([{ features: [] }, { features: undefined }])("adversarial absent provider capability never exposes update commands: %j", async ({ features }) => {
  const html = await machines(features, true);
  expect(html).not.toContain('aria-label="Check Codex updates on Test machine"');
  expect(html).not.toContain('aria-label="Check Claude Code updates on Test machine"');
});

test("missing agent/plugin update state preserves independent provider controls", async () => {
  const html = await machines(["provider_cli_updates@1", "omp_update_pair@1"], false, true);
  expect(html).toContain('aria-label="Check Codex updates on Test machine"');
  expect(html).toContain('aria-label="Check Claude Code updates on Test machine"');
  expect(html).not.toContain('aria-label="Update OMP and omp-noli together on Test machine"');
});
