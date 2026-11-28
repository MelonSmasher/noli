import { expect, test } from "bun:test";
import { compileModule } from "svelte/compiler";
import { readFile } from "node:fs/promises";
import { editableIssueBody } from "../forge-issue-writes";

// Compile production runes against the client runtime, bypassing Bun's server export condition.
// The generated data module cannot be imported statically.
const internal = new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
const { flush, tick } = await import(internal);

async function moduleFor(code: string) {
  const js = new Bun.Transpiler({ loader: "ts" }).transformSync(code);
  const compiled = compileModule(js, { filename: "reactive-bindings.svelte.js", generate: "client", dev: false }).js.code;
  return import(`data:text/javascript;base64,${Buffer.from(compiled.replace(/['"]svelte(?:\/internal\/client)?['"]/g, JSON.stringify(internal))).toString("base64")}`);
}

async function settle() { flush(); await tick(); flush(); }

function between(source: string, start: string, end: string) {
  const first = source.indexOf(start), last = source.indexOf(end, first);
  if (first < 0 || last < first) throw new Error(`Missing production block ${start}`);
  return source.slice(first, last);
}

for (const [filename, name] of [["InputDock.svelte", "keepAnswersButton"], ["ForgeApprovalQueue.svelte", "historySummary"], ["ForgeApprovalQueue.svelte", "dockElement"]]) {
  test(`${filename} publishes later ${name} bindings, including replacement and removal`, async () => {
    const source = await readFile(new URL(filename!, import.meta.url), "utf8");
    const declaration = between(source, `  let ${name}`, "\n");
    const module = await moduleFor(`
      export function mount(record) {
        let bind;
        const dispose = $effect.root(() => {
          ${declaration}
          $effect(() => record(${name}));
          bind = value => { ${name} = value; };
        });
        return { bind, dispose };
      }
    `);
    const observed: unknown[] = [];
    const mounted = module.mount((value: unknown) => observed.push(value));
    try {
      await settle();
      const first = Object.freeze({ id: "first" }), replacement = Object.freeze({ id: "replacement" });
      mounted.bind(first); await settle();
      mounted.bind(replacement); await settle();
      mounted.bind(undefined); await settle();
      expect(observed).toEqual([undefined, first, replacement, undefined]);
    } finally { mounted.dispose(); }
  });
}

test("issue editor adopts later mutation and saved-draft props without making local edits read-only", async () => {
  const source = await readFile(new URL("issues/IssueEditor.svelte", import.meta.url), "utf8");
  const fields = between(source, "  let title =", "  let preview =");
  const module = await moduleFor(`
    export function mount(editableIssueBody) {
      let api;
      const dispose = $effect.root(() => {
        let initial = $state.raw({ action: "edit", title: "Old title", body: "Old body" });
        let saved = $state.raw(null);
        ${fields}
        api = {
          initial(value) { initial = value; }, saved(value) { saved = value; },
          editTitle(value) { title = value; }, editDraft(value) { draft = value; },
          state() { return { title, body, values, label, milestone, draft }; }
        };
      });
      return { api, dispose };
    }
  `);
  const { api, dispose } = module.mount(editableIssueBody);
  try {
    expect(api.state()).toMatchObject({ title: "Old title", body: "Old body", draft: null });
    api.editTitle("My unsaved title");
    expect(api.state().title).toBe("My unsaved title");
    api.initial({ action: "edit", title: "Later title", body: "Later body" });
    expect(api.state()).toMatchObject({ title: "Later title", body: "Later body" });
    for (const [mutation, field, value] of [
      [{ action: "add_labels", labels: ["bug", "triage"] }, "values", "bug, triage"],
      [{ action: "assignees", users: ["alice", "bob"] }, "values", "alice, bob"],
      [{ action: "remove_label", label: "obsolete" }, "label", "obsolete"],
      [{ action: "milestone", milestone: "next" }, "milestone", "next"],
    ] as const) {
      api.initial(mutation);
      expect(api.state()[field]).toBe(value);
    }
    api.saved({ id: "draft", revision: 1 });
    expect(api.state().draft).toEqual({ id: "draft", revision: 1 });
    api.editDraft({ id: "draft", revision: 2 });
    expect(api.state().draft.revision).toBe(2);
    api.saved({ id: "later-draft", revision: 3 });
    expect(api.state().draft).toEqual({ id: "later-draft", revision: 3 });
  } finally { dispose(); }
});
