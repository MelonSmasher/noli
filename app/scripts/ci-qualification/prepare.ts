#!/usr/bin/env bun
// Creates a private renderer copy. Product components, API and store remain unchanged.
import { cpSync, existsSync, lstatSync, mkdirSync, symlinkSync } from "node:fs";
import { basename, join, resolve } from "node:path";
const [sourceArg, destinationArg, manifestArg] = process.argv.slice(2);
if (!sourceArg || !destinationArg || !manifestArg) throw Error("bun prepare.ts <source-app> <new-scratch-app> <private-fixture.json>");
const source = resolve(sourceArg), destination = resolve(destinationArg), manifestPath = resolve(manifestArg);
const mode = lstatSync(manifestPath);
if (!mode.isFile() || (mode.mode & 0o777) !== 0o600 || mode.uid !== process.getuid!()) throw Error("Use the current user's private fixture manifest");
const { manifest, capability } = await Bun.file(manifestPath).json();
const bridge = new URL(manifest.bridge);
if (bridge.hostname !== "127.0.0.1" || bridge.protocol !== "http:" || !/^[a-f0-9]{64}$/.test(capability)) throw Error("Invalid private bridge");
if (existsSync(destination) || destination.startsWith(source + "/")) throw Error("Scratch destination must be new and outside the source app");
mkdirSync(destination, { recursive: true, mode: 0o700 });
cpSync(source, destination, { recursive: true, filter: path => !["node_modules", "build", ".svelte-kit", "target"].includes(basename(path)) });
symlinkSync(join(source, "node_modules"), join(destination, "node_modules"), "dir");
const ipc = await Bun.file(join(import.meta.dir, "ipc.js")).text();
const html = await Bun.file(join(destination, "src/app.html")).text();
if (!html.includes("<head>")) throw Error("Missing app head anchor");
await Bun.write(join(destination, "src/app.html"), html.replace("<head>", `<head><script>window.__CI_BRIDGE__=${JSON.stringify({ base: bridge.origin, capability })};</script><script>${ipc}</script>`));
const route = join(destination, "src/routes/ci-qualification");
mkdirSync(route, { recursive: true });
await Bun.write(join(route, "+page.ts"), "export const ssr = false;\n");
await Bun.write(join(route, "+page.svelte"), `<script lang="ts">
  import { onMount } from "svelte";
  import ForgeCiExplorer from "$lib/components/ForgeCiExplorer.svelte";
  import ForgeApprovalQueue from "$lib/components/ForgeApprovalQueue.svelte";
  import { store } from "$lib/store.svelte";
  import { ciApprovalSubject } from "$lib/forge-ci-actions";
  import type { ForgeCiInspectionContext } from "$lib/forge-ci";
  type Context = ForgeCiInspectionContext & { provider: string };
  type RevealObservation = { operationId: string; settled: boolean; revealed: boolean | null };
  declare global { interface Window { __ciFixture: { control(action: string, args?: Record<string, unknown>): Promise<any>; observe?: () => unknown } } }
  let contexts = $state<Context[]>([]);
  let selected = $state(0);
  let mounted = $state(true);
  let ready = $state(false);
  let approvalQueue = $state<{ reveal(operationId: string): Promise<boolean> }>();
  const context = $derived(contexts[selected]);
  const subject = $derived(context ? ciApprovalSubject(context.owner) : null);
  const actingAccount = $derived(context?.owner.type === "repository" ? context.owner.account : null);
  const reveals: RevealObservation[] = [];
  const preparedCallbacks: { operationId: string }[] = [];
  // These tokens report object identity only. They never participate in authority checks.
  const identities = new WeakMap<object, number>();
  let identitySequence = 0;
  function identity(value: object | null | undefined) {
    if (!value) return null;
    if (!identities.has(value)) identities.set(value, ++identitySequence);
    return identities.get(value);
  }
  function revealApproval(operationId: string) {
    preparedCallbacks.push({ operationId });
    const observation: RevealObservation = { operationId, settled: false, revealed: null };
    reveals.push(observation);
    void (approvalQueue?.reveal(operationId) ?? Promise.resolve(false)).then(revealed => {
      observation.revealed = revealed;
      observation.settled = true;
    });
  }
  onMount(() => {
    window.__ciFixture.observe = () => {
      const server = context && store.servers[context.machineId];
      const info = server?.info;
      return {
        mounted, selected, context: context && $state.snapshot(context), subject: subject && $state.snapshot(subject), actingAccount,
        connected: !!context && store.isConnected(context.machineId), generation: server?.generation,
        identities: { server: identity(server), info: identity(info), forges: identity(info?.forges) },
        serverId: info?.server_id, sourceRevision: info?.source_revision, approvalRevision: info?.forge_approval_revision,
        inputs: context && subject ? $state.snapshot(store.forgeApprovalInputs(context.machineId, subject)) : [],
        reveals: reveals.map(value => ({ ...value })),
        preparedCallbacks: preparedCallbacks.map(value => ({ ...value })),
      };
    };
    void store.boot().then(async () => {
      const manifest = await window.__ciFixture.control("manifest");
      contexts = manifest.contexts;
      if (!contexts.length || contexts.some(value => value.owner.type !== "repository")) throw Error("Native repository owners required");
      ready = true;
    });
    return () => { delete window.__ciFixture.observe; };
  });
</script>
<main style="max-width: 1000px; margin: 20px auto; padding: 20px;">
  <nav aria-label="CI qualification controls">
    <label>Repository <select aria-label="Qualification repository" bind:value={selected}>{#each contexts as context, index}<option value={index}>{context.provider}</option>{/each}</select></label>
    <button class="btn ghost sm" type="button" onclick={() => mounted = !mounted}>{mounted ? "Unmount CI" : "Mount CI"}</button>
  </nav>
  {#if store.bootError}<p role="alert">{store.bootError}</p>{/if}
  {#if ready && mounted && context && subject}
    <ForgeCiExplorer {context} onselect={selection => { contexts[selected] = { ...contexts[selected], selection }; }} onprepared={revealApproval} />
    {#key context.machineId + ":" + JSON.stringify(subject)}
      <ForgeApprovalQueue bind:this={approvalQueue} machineId={context.machineId} {subject} {actingAccount} available={store.isConnected(context.machineId) && !!actingAccount} />
    {/key}
  {/if}
</main>\n`);
console.log(JSON.stringify({ destination, url: "http://127.0.0.1:5180/ci-qualification", sourceComponents: ["ForgeCiExplorer.svelte", "ForgeApprovalQueue.svelte"], limits: ["Private generated composition, not ordinary TasksView or packaged WebView", "Controlled TLS/native Pool, not live-forge or fleet qualification"] }));
