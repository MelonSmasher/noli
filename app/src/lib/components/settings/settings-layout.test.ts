import { expect, test } from "bun:test";
import { render } from "svelte/server";
import { normalizeMarkup, primitiveImports, serverComponent } from "../../../../test/settings-render";

// The settings primitives, compiled from source and rendered on the server. Each harness is a
// small Svelte component that uses them as pages do.
async function harness(markup: string) {
  const source = `<script lang="ts">
    import SettingsPage from "./SettingsPage.svelte";
    import SettingsSection from "./SettingsSection.svelte";
    import SettingsRow from "./SettingsRow.svelte";
    import SettingsEmpty from "./SettingsEmpty.svelte";
    import SettingsLoading from "./SettingsLoading.svelte";
    import StatusChip from "./StatusChip.svelte";
  </script>${markup}`;
  const url = await serverComponent(source, await primitiveImports());
  // The compiled harness is a runtime data: URL; no static import can name it.
  return normalizeMarkup(render((await import(url)).default).body);
}
const attribute = (html: string, tag: string, name: string) => [...html.matchAll(new RegExp(`<${tag}\\b[^>]*\\b${name}="([^"]*)"`, "g"))].map(match => match[1]);

test("a row's title labels its control and its description describes it", async () => {
  const html = await harness(`<SettingsRow title="Follow-up behavior" description="What sending does" controlId="follow-up">
    {#snippet control({ id, describedby })}<select {id} aria-describedby={describedby}><option>Steer</option></select>{/snippet}
  </SettingsRow>`);
  expect(html).toContain('<label class="title" for="follow-up">Follow-up behavior</label>');
  expect(attribute(html, "select", "id")).toEqual(["follow-up"]);
  expect(attribute(html, "select", "aria-describedby")).toEqual(["follow-up-description"]);
  expect(html).toMatch(/<p class="description" id="follow-up-description">What sending does<\/p>/);
});

test("a row without a control id still pairs its label and control", async () => {
  const html = await harness(`<SettingsRow title="Radio">{#snippet control({ id, describedby })}<input type="checkbox" {id} aria-describedby={describedby} />{/snippet}</SettingsRow>`);
  const [labelFor] = attribute(html, "label", "for");
  expect(labelFor).toBeTruthy();
  expect(attribute(html, "input", "id")).toEqual([labelFor]);
  // No description, so nothing to describe the control with.
  expect(attribute(html, "input", "aria-describedby")).toEqual([]);
});

test("two rows on one page never share a control id", async () => {
  const html = await harness(`<SettingsRow title="One">{#snippet control({ id })}<input {id} />{/snippet}</SettingsRow><SettingsRow title="Two">{#snippet control({ id })}<input {id} />{/snippet}</SettingsRow>`);
  const ids = attribute(html, "input", "id");
  expect(new Set(ids).size).toBe(2);
  expect(attribute(html, "label", "for")).toEqual(ids);
});

test("action rows keep the button's own name instead of a label", async () => {
  const html = await harness(`<SettingsRow title="Parakeet" description="Downloaded" labelled={false}>{#snippet control()}<button>Delete</button>{/snippet}</SettingsRow>`);
  expect(html).not.toContain("<label");
  expect(html).toContain('<span class="title">Parakeet</span>');
});

test("rows render status, mixed and exception slots in the text column, and a search anchor", async () => {
  const html = await harness(`<SettingsRow id="chat-width" title="Chat width" mixed="chat_width">
    {#snippet status()}<span>Saved</span>{/snippet}
    {#snippet preference()}<span>Changed on this machine</span><button>Reset</button>{/snippet}
    {#snippet control({ id })}<select {id}></select>{/snippet}
  </SettingsRow>`);
  expect(html).toMatch(/<div class="settings-row" id="chat-width" data-slot="settings-row">/);
  const text = html.slice(html.indexOf('<div class="text">'), html.indexOf('<div class="control">'));
  expect(text).toContain('<div class="status"><span>Saved</span></div>');
  expect(text).toContain('data-mixed="chat_width"');
  expect(text).toContain("Changed on this machine");
  expect(text).toContain("Reset");
});

test("a section has one heading style, an optional device chip and a labelled group", async () => {
  const html = await harness(`<SettingsSection id="terminal" title="Terminal" description="Saved here." device><p>row</p></SettingsSection>`);
  expect(html).toMatch(/<section class="settings-section" id="terminal" aria-labelledby="terminal-heading">/);
  expect(html).toContain('<h2 id="terminal-heading">Terminal</h2>');
  expect(html).toContain("This device");
  expect(html).toContain('<p class="description">Saved here.</p>');
  expect(html).toContain('<div class="settings-group grouped"><p>row</p></div>');
});

test("a hidden title stays as the section's accessible name", async () => {
  const html = await harness(`<SettingsSection title="Themes" hideTitle variant="plain"><p>themes</p></SettingsSection>`);
  const [labelledby] = attribute(html, "section", "aria-labelledby");
  expect(html).toContain(`<h2 class="sr-only" id="${labelledby}">Themes</h2>`);
  expect(html).not.toContain("This device");
  expect(html).toContain('<div class="settings-group plain">');
});

test("a disabled section disables its rows through one fieldset", async () => {
  const html = await harness(`<SettingsSection title="Cleanup" disabled label="Worktree cleanup"><p>row</p></SettingsSection>`);
  expect(html).toContain('<fieldset class="settings-group grouped" disabled="" aria-label="Worktree cleanup">');
  const enabled = await harness(`<SettingsSection title="Cleanup" disabled={false}><p>row</p></SettingsSection>`);
  expect(enabled).toContain('<fieldset class="settings-group grouped">');
});

test("empty and loading states are shared components", async () => {
  const html = await harness(`<SettingsEmpty icon="archive" title="No archived threads" description="Archive a thread to keep it here.">{#snippet action()}<button>Open</button>{/snippet}</SettingsEmpty><SettingsLoading label="Loading archived threads…" />`);
  expect(html).toContain('<i data-icon="archive">');
  expect(html).toContain('<p class="title">No archived threads</p>');
  expect(html).toContain('<div class="action"><button>Open</button></div>');
  expect(html).toContain('class="settings-loading loading-delay" aria-busy="true"');
  expect(html).toContain('<span class="sr-only" role="status">Loading archived threads…</span>');
  expect(html).not.toContain('class="spinner sm"');
});

test("the page title precedes scope and action, both before section headings", async () => {
  const html = await harness(`<SettingsPage title="Providers" width="wide">{#snippet scopeControl()}<label>View accounts for<select><option>All machines</option></select></label>{/snippet}{#snippet action()}<button>Add account</button>{/snippet}<h2>Accounts</h2></SettingsPage>`);
  expect(html).toMatch(/<h1 tabindex="-1">Providers<\/h1>.*View accounts for.*<button>Add account<\/button>.*<h2>Accounts<\/h2>/s);
});

test("account removal and disconnection live only in each page's Danger section, which comes last", async () => {
  for (const [file, action] of [["GatewaySettings.svelte", "removeAccount(account,"], ["ForgeAccounts.svelte", "Disconnect…"]] as const) {
    const source = await Bun.file(new URL(file, import.meta.url)).text();
    const markup = source.slice(source.indexOf("</script>"));
    const danger = markup.indexOf('title="Danger"');
    expect(danger).toBeGreaterThan(0);
    const end = markup.indexOf("</SettingsSection>", danger);
    const uses = [...markup.matchAll(new RegExp(action.replace(/[()…]/g, "\\$&"), "g"))].map(match => match.index);
    expect(uses.length).toBeGreaterThan(0);
    for (const index of uses) expect(index > danger && index < end).toBe(true);
    // Nothing but the closing markup follows the Danger section on the page.
    expect(markup.slice(end).match(/<Settings(Section|Row)\b/g)).toBeNull();
  }
});

test("connection and account states share one status chip", async () => {
  const html = await harness(`<StatusChip tone="ok" label="Connected" /><StatusChip tone="warn" label="Reconnecting (attempt 2)" busy detail="Reconnecting to perf-remote" />`);
  expect(html).toContain('<span class="status-chip ok"><span class="dot"></span><span class="label">Connected</span></span>');
  expect(html).toContain('<span class="status-chip warn" data-tooltip="Reconnecting to perf-remote"><span class="spinner sm"></span><span class="label">Reconnecting (attempt 2)</span></span>');
  for (const file of ["MachinesSettings.svelte", "GatewaySettings.svelte", "ForgeAccounts.svelte", "forge/Repositories.svelte"]) {
    const source = await Bun.file(new URL(file, import.meta.url)).text();
    expect(source).toContain("<StatusChip ");
    expect(source).not.toMatch(/class="(status|pill)\b/);
  }
});

test("a collapsed section hides its group but keeps the rows mounted, as <details> did", async () => {
  const html = await harness(`<SettingsSection title="Resources" collapsed><textarea>unsaved draft</textarea></SettingsSection>`);
  expect(html).toContain('<div class="settings-group grouped" hidden=""><textarea>unsaved draft</textarea></div>');
  const native = await Bun.file(new URL("native/NativeSettings.svelte", import.meta.url)).text();
  expect(native).toContain("collapsed={!open[key]}");
  expect(native).not.toContain("{#if open[key]}");
});

test("inherited preferences hide source and reset controls but retain explicit default and inheritance actions in a disclosure", async () => {
  const entry = { key: { field: "default_workspace" }, candidates: [], conflict: false, fleet: { mode: "set", value: { field: "default_workspace", value: "worktree" } } };
  const component = await serverComponent(new URL("PreferenceScope.svelte", import.meta.url), [
    [/['"]@melonsmasher\/noli-presentation\/timeline['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline"))],
  ]);
  // The component URL is generated by the Svelte compiler; no static import can name it.
  const html = normalizeMarkup(render((await import(component)).default, { props: { entry, scope: "this_machine", onchange() {} } }).body);
  expect(html).not.toContain("Changed on this machine");
  expect(html).not.toContain("Reset");
  const disclosure = html.match(/<details class="options">([\s\S]*?)<\/details>/)?.[1];
  expect(disclosure).toContain("Use default");
  expect(disclosure).toContain("Inherit fleet");
  expect(html).not.toContain('<details class="options" open');
});

test("local overrides, local defaults and fleet values expose a reset without displaying inherited source labels", async () => {
  const component = await serverComponent(new URL("PreferenceScope.svelte", import.meta.url), [
    [/['"]@melonsmasher\/noli-presentation\/timeline['"]/g, JSON.stringify(import.meta.resolve("@melonsmasher/noli-presentation/timeline"))],
  ]);
  const value = { mode: "set", value: { field: "default_workspace", value: "worktree" } };
  for (const [scope, desired, label] of [["this_machine", value, "Changed on this machine"], ["this_machine", { mode: "default" }, "Default on this machine"], ["fleet", value, "Set for all machines"]] as const) {
    const entry = { key: { field: "default_workspace" }, candidates: [], conflict: false, [scope === "fleet" ? "fleet" : "local"]: desired };
    // The component URL is generated by the Svelte compiler; no static import can name it.
    const html = normalizeMarkup(render((await import(component)).default, { props: { entry, scope, onchange() {} } }).body);
    const optionsStart = html.indexOf('<details class="options">');
    const visible = optionsStart < 0 ? html : html.slice(0, optionsStart);
    expect(visible).toContain(label);
    expect(visible).toContain('aria-label="Reset default workspace"');
    expect(visible).not.toContain("Use default");
    expect(visible).not.toContain("Inherit fleet");
    expect(html).not.toContain('aria-label="Inherit fleet for default workspace"');
    if (scope === "this_machine") expect(html).toContain('aria-label="Use default for default workspace"');
    else {
      expect(html).not.toContain('aria-label="Use default for default workspace"');
      expect(html).not.toContain('class="options"');
    }
  }
});
