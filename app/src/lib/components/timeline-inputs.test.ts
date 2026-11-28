import { expect, test } from "bun:test";
import { compile, compileModule } from "svelte/compiler";
import { render } from "svelte/server";
import { askAnswers, askDraft, firstMissingAskQuestion, forgetAskDraft } from "@melonsmasher/noli-presentation/timeline";
import type { AskQuestion } from "@melonsmasher/noli-contracts";

const runtime = new URL("../../../node_modules/svelte/src/internal/server/index.js", import.meta.url).href;
const dataModule = (code: string) => `data:text/javascript;base64,${Buffer.from(code).toString("base64")}`;
const stub = dataModule(compile("<span></span>", { generate: "server" }).js.code.replace(/['"]svelte\/internal\/server['"]/g, JSON.stringify(runtime)));
async function row(file: string, script: string, start?: string, end?: string) {
  const source = await Bun.file(new URL(file, import.meta.url)).text();
  const from = start ? source.indexOf(start) : source.indexOf("</script>") + 9;
  const to = end ? source.indexOf(end, from) : source.indexOf("<style>");
  if (from < 0 || to < from) throw new Error(`Missing production markup in ${file}`);
  const code = compile(`<script lang="ts">${script}</script>{#if true}${source.slice(from, to)}{/if}`, { generate: "server" }).js.code
    .replace(/['"]svelte\/internal\/server['"]/g, JSON.stringify(runtime));
  // Compiled production fragments only have a module URL at runtime.
  const component = (await import(dataModule(code))).default;
  return render(component).body;
}
const imports = `import Icon from '${stub}';`;
const noInputs = (html: string) => expect(html).not.toMatch(/<(?:button|input|select|textarea|form)\b/);

test("active subagent timeline card only navigates to its child", async () => {
  const html = await row("SubagentCard.svelte", `${imports}
    import SubagentAvatar from '${stub}'; import SubagentElapsed from '${stub}'; import SubagentHoverCard from '${stub}'; import SubagentReport from '${stub}'; import StatusGlyph from '${stub}';
    const agent = { id: 'child', agent: 'worker' }, status = 'running', title = 'Worker', compact = false, active = true, finished = false, notification = null, metrics = false, detail = 'Working', summary = 'Running', summaryId = 'summary', canStop = true, stopping = false, anchor = null;
    const glyph = { kind: 'running', label: 'Running' }; const onopen = () => {}, stop = () => {}, agentStartMs = () => 0, statusLabel = () => 'Running'; let row = null, hovered = false, focused = false;`);
  noInputs(html);
  expect(html).toContain('href="#agent-child"');
});

for (const kind of ["prompt", "user_message"]) test(`${kind} branch point navigates to dock without a decision control`, async () => {
  const start = kind === "prompt" ? '  {@const body = item.body}' : '  {@const receipt = annotation?.receipt}';
  const source = await Bun.file(new URL("TimelineItemView.svelte", import.meta.url)).text();
  const branch = source.indexOf(`{:else if item.body.kind === "${kind}"}`);
  const from = source.indexOf(start, branch);
  const to = source.indexOf('{:else if item.body.kind ===', from);
  const markup = source.slice(from, to);
  const html = await row("TimelineItemView.svelte", `${imports} import Markdown from '${stub}'; import ProviderError from '${stub}';
    const item = { id: 'message', entry_id: 'entry', created_ms: 1, body: { kind: '${kind}', text: 'Branch here', delivery: 'prompt', state: 'sent' } };
    const promptFolded = false, longPrompt = () => false, copyStatus = 'idle', copy = () => {}, promptText = 'Branch here', deliveryLabel = () => null;
    const store = { canCancelPending: () => false }, onBranch = () => {}, onOpenBranch = () => {}, clockTime = () => '12:00', annotation = null, PROMPT_STATE_LABEL = { sent: null }, RECEIPT_LABEL = {};`, source.slice(from, from + 60), source.slice(to, to + 60));
  noInputs(html.replace(/<button\b[^>]*aria-label="Copy full message"[^>]*>[\s\S]*?<\/button>/g, ""));
  expect(html).toContain('aria-label="Copy full message"');
  expect(markup).toContain('href="#branch-thread"');
});

test("attachment timeline row opens its download panel without transfer controls", async () => {
  const html = await row("AttachmentCard.svelte", `${imports}
    const body = { attachment_id: 'attachment', name: 'report.txt', size: 10 }, machineId = 'local', threadId = 'thread', sizeLabel = '10 bytes', requestId = null, cancelling = false, status = null, error = null, download = () => {}, cancel = () => {}, open = () => {}, actions = { openAttachment() {} }; let card = null;`);
  noInputs(html);
  expect(html).toContain('href="#attachment-download"');
});

test("provider diagnostics is a navigation link, not an input", async () => {
  const html = await row("ProviderError.svelte", `${imports}
    const parsed = null, title = 'Turn failed', id = 'error', error = 'Provider failed', retryable = false, detailsOnly = false, machineId = 'local', threadId = 'thread', timeline = { open: new Set() }, settingsScope = { busy: false }, openDiagnostics = () => {};`);
  noInputs(html);
  expect(html).toContain('href="#diagnostics"');
});

test("dock actions retain the selected message and attachment owner, and clear on conversation changes", async () => {
  const source = await Bun.file(new URL("ThreadView.svelte", import.meta.url)).text();
  const start = source.indexOf("  let branchPoint =");
  const end = source.indexOf("  // Session setup", start);
  if (start < 0 || end < start) throw new Error("Missing production dock actions");
  const internal = new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(`
    export function mount() {
      let api;
      const dispose = $effect.root(() => {
        let conversationKey = $state('machine/thread#binding/root'), canBranch = $state(true), view = $state(null);
        const calls = [], focused = [];
        const store = { branch(id) { calls.push(id); } }, tick = async () => {};
        const ATTACHMENT_NAVIGATION = Symbol(), setContext = () => {};
        ${source.slice(start, end)}
        branchAction = { focus() { focused.push('branch'); } };
        attachmentPanel = { focus() { focused.push('attachment'); } };
        api = { calls, focused, openBranch, branchHere, openAttachment: attachmentActions.openAttachment,
          state: () => ({ branchPoint, attachment }), switchConversation() { conversationKey = 'other/thread#binding/root'; },
          transferState: () => ({ downloading: attachmentDownloading, notice: attachmentNotice }),
          setDownloading(value) { attachmentDownloading = value; }, closeAttachment,
          block(value = true) { canBranch = !value; } };
      });
      return { api, dispose };
    }
  `);
  const compiled = compileModule(js, { filename: "dock-actions.svelte.js", generate: "client", dev: false }).js.code
    .replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(internal));
  // Production rune fragments and their matching runtime are selected after compilation.
  const [{ mount }, { flush }] = await Promise.all([import(dataModule(compiled)), import(internal)]);
  const { api, dispose } = mount();
  try {
    flush();
    const item = { id: "message", entry_id: "selected-entry", body: { kind: "prompt", text: "Branch here" } };
    await api.openBranch(item);
    expect(api.calls).toEqual([]);
    expect(api.focused).toEqual(["branch"]);
    api.branchHere();
    expect(api.calls).toEqual(["selected-entry"]);
    expect(api.state().branchPoint).toBeNull();
    await api.openBranch(item);
    api.block();
    api.branchHere();
    expect(api.calls).toEqual(["selected-entry"]);
    const body = { kind: "attachment", attachment_id: "file", name: "report.json", size: 12 };
    await api.openAttachment(body, "owning-machine", "owning-thread");
    expect(api.state().attachment).toEqual({ body, machineId: "owning-machine", threadId: "owning-thread" });
    expect(api.focused).toEqual(["branch", "branch", "attachment"]);
    api.setDownloading(true);
    const second = { ...body, attachment_id: "second-file", name: "second.json" };
    for (const [nextBody, machine, thread] of [[second, "owning-machine", "owning-thread"], [body, "another-machine", "owning-thread"], [body, "owning-machine", "another-thread"]]) {
      await api.openAttachment(nextBody, machine, thread);
      expect(api.state().attachment).toEqual({ body, machineId: "owning-machine", threadId: "owning-thread" });
      expect(api.transferState()).toEqual({ downloading: true, notice: "Finish or cancel the download of report.json before opening another attachment." });
    }
    await api.openAttachment(body, "owning-machine", "owning-thread");
    expect(api.transferState()).toEqual({ downloading: true, notice: "" });
    api.setDownloading(false);
    await api.openAttachment(second, "owning-machine", "owning-thread");
    expect(api.state().attachment?.body).toEqual(second);
    api.setDownloading(true);
    api.closeAttachment();
    expect(api.state().attachment).toBeNull();
    expect(api.transferState()).toEqual({ downloading: false, notice: "" });
    await api.openAttachment(body, "owning-machine", "owning-thread");
    api.setDownloading(true);
    api.block(false);
    api.switchConversation();
    // Reject a stale click even before the identity-reset effect flushes.
    api.branchHere();
    expect(api.calls).toEqual(["selected-entry"]);
    flush();
    expect(api.state()).toEqual({ branchPoint: null, attachment: null });
    expect(api.transferState()).toEqual({ downloading: false, notice: "" });
    api.branchHere();
    expect(api.calls).toEqual(["selected-entry"]);
  } finally { dispose(); }
});

const formQuestions: AskQuestion[] = [
  { id: "short", header: null, question: "Where should it go?", options: [], multi: false, recommended: null,
    form: { required: true, custom: false, initial: [], custom_value: "", text: { value: "  Destination  ", placeholder: "Choose a destination", multiline: false }, context: "Keep the path relative.", error: "That path is not available." } },
  { id: "long", header: "Details", question: "Anything else?", options: [], multi: false, recommended: null,
    form: { required: false, custom: false, initial: [], custom_value: "", text: { value: "First line\n  Second line", placeholder: "Additional details", multiline: true }, context: null, error: null } },
  { id: "choices", header: null, question: "Which targets?", options: [{ label: "Desktop", description: null, preview: null }], multi: true, recommended: null,
    form: { required: false, custom: false, initial: ["Desktop"], custom_value: "", text: null, context: null, error: null } },
];

test("the dock renders native text controls, defaults and validation descriptions together with explicit choices", async () => {
  const requestId = "render-form";
  const draft = askDraft(requestId, formQuestions);
  try {
    const html = await row("AskQuestions.svelte", `
      const questions = ${JSON.stringify(formQuestions)}, draft = ${JSON.stringify(draft)}, requestId = ${JSON.stringify(requestId)}, componentId = 'form-test', disabled = false;
      const answers = ${JSON.stringify(askAnswers(formQuestions, draft))}, missingQuestion = ${firstMissingAskQuestion(formQuestions, draft)};
      const submit = () => {}, choose = () => {}, custom = () => {}, focusMissing = () => {}, splitRecommended = label => ({ text: label, recommended: false }); let form;
    `);
    expect((html.match(/<fieldset\b/g) ?? []).length).toBe(3);
    expect((html.match(/<textarea\b/g) ?? []).length).toBe(1);
    expect(html).toMatch(/<input[^>]*type="text"[^>]*value="  Destination  "[^>]*required[^>]*placeholder="Choose a destination"[^>]*aria-invalid="true"[^>]*aria-describedby="form-test-0-description"/);
    expect(html).toMatch(/<textarea[^>]*placeholder="Additional details"[^>]*>First line\n  Second line<\/textarea>/);
    expect(html).toMatch(/<input[^>]*type="checkbox"[^>]*checked/);
    expect(html).toContain('id="form-test-0-description"');
    expect(html).toContain("Keep the path relative.");
    expect(html).toContain("That path is not available.");
    expect((html.match(/type="submit"/g) ?? []).length).toBe(1);
  } finally { forgetAskDraft(requestId); }
});

test("form timeline details expose questions and validation without editable answer controls", async () => {
  const body = { kind: "input", request_id: "read-only-form", state: "live", title: "Questions", answer: null, prompt: { kind: "ask", questions: formQuestions } };
  const html = await row("InputCard.svelte", `${imports} import StatusGlyph from '${stub}'; import ForgeApproval from '${stub}'; import ForgeGrants from '${stub}';
    const body = ${JSON.stringify(body)}, open = true, answer = null, custom = false, expandable = true, icon = 'chat', status = { kind: 'pending', label: 'Waiting' };
    const toggle = () => {}, splitRecommended = label => ({ text: label, recommended: false });
  `);
  // The one disclosure button only expands the read-only timeline details.
  noInputs(html.replace(/<button\b[^>]*>[\s\S]*?<\/button>/, ""));
  for (const question of formQuestions) expect(html).toContain(question.question);
  expect(html).toContain("Keep the path relative.");
  expect(html).toContain("That path is not available.");
});

/** Run the production form's rune logic and event handlers, without replacing its draft helpers. */
async function editableForm(id: string, fields: AskQuestion[]) {
  const source = await Bun.file(new URL("AskQuestions.svelte", import.meta.url)).text();
  const start = source.indexOf("  let draft =");
  const end = source.indexOf("</script>", start);
  if (start < 0 || end < start) throw new Error("Missing production form logic");
  const internal = new URL("../../../node_modules/svelte/src/internal/client/index.js", import.meta.url).href;
  const svelte = new URL("../../../node_modules/svelte/src/index-client.js", import.meta.url).href;
  const presentation = import.meta.resolve("@melonsmasher/noli-presentation/timeline");
  const js = new Bun.Transpiler({ loader: "ts", deadCodeElimination: false }).transformSync(`
    import { untrack } from ${JSON.stringify(svelte)};
    import { askActivityAnswers, askAnswers, askDraft, chooseAskOption, firstMissingAskQuestion, rememberAskDraft, writeAskCustom } from ${JSON.stringify(presentation)};
    export function mount(id, fields) {
      let api;
      const dispose = $effect.root(() => {
        let requestId = $state(id), questions = $state.raw(fields), disabled = $state(false);
        const activity = [], submissions = [];
        const onactivity = answers => activity.push(answers), onanswer = async answer => { submissions.push(answer); return false; };
        ${source.slice(start, end)}
        api = { activity, submissions, custom: (index, value) => custom(questions[index], value), choose: (index, value) => choose(questions[index], value),
          state: () => ({ draft, answers }), disable(value) { disabled = value; }, submit: () => submit({ preventDefault() {} }),
          retry(id, fields) { requestId = id; questions = fields; } };
      });
      return { api, dispose };
    }
  `);
  const compiled = compileModule(js, { filename: "editable-form.svelte.js", generate: "client", dev: false }).js.code
    .replace(/['"]svelte\/internal\/client['"]/g, JSON.stringify(internal));
  const [{ mount }, { flush }] = await Promise.all([import(dataModule(compiled)), import(internal)]);
  const mounted = mount(id, fields);
  flush();
  return { ...mounted, flush };
}

test("actual timed text and choice edits send partial literal drafts, not submissions or unchanged values", async () => {
  const fields = formQuestions.map((question, index) => index === 0 ? { ...question, form: { ...question.form!, inactivity_timeout_ms: 1000 } } : question);
  const id = "form-live-edits";
  const { api, dispose, flush } = await editableForm(id, fields);
  try {
    expect(api.activity).toEqual([]);
    api.custom(0, " \t\n ");
    flush();
    expect(api.state().answers).toBeNull();
    expect(api.activity[0]).toEqual([
      { id: "short", selected_options: [], custom_input: " \t\n " },
      { id: "long", selected_options: [], custom_input: "First line\n  Second line" },
      { id: "choices", selected_options: ["Desktop"], custom_input: null },
    ]);
    api.custom(0, " \t\n ");
    api.choose(2, "Unknown");
    expect(api.activity).toHaveLength(1);
    api.choose(2, "Desktop");
    expect(api.activity.at(-1)[2]).toEqual({ id: "choices", selected_options: [], custom_input: null });
    expect(api.submissions).toEqual([]);
    api.disable(true);
    api.custom(0, "disabled edit");
    api.choose(2, "Desktop");
    expect(api.activity).toHaveLength(2);
    expect(askDraft(id, fields).short?.custom).toBe(" \t\n ");
  } finally { dispose(); forgetAskDraft(id); }
});

test("validation retries report corrections only after edits and untimed forms stay unchanged", async () => {
  const first = { ...formQuestions[0]!, form: { ...formQuestions[0]!.form!, inactivity_timeout_ms: 1000 } };
  const retry = { ...first, form: { ...first.form!, error: "Correct this answer.", text: { ...first.form!.text!, value: "  Retry literal\n" } } };
  const { api, dispose, flush } = await editableForm("activity-before-validation", [first]);
  try {
    api.retry("activity-validation-retry", [retry]);
    flush();
    expect(api.activity).toEqual([]);
    expect(api.state().draft.short.custom).toBe("  Retry literal\n");
    api.custom(0, "  Corrected literal\n");
    expect(api.activity).toEqual([[{ id: "short", selected_options: [], custom_input: "  Corrected literal\n" }]]);
    for (const [id, field] of [
      ["activity-disabled-timeout", { ...first, form: { ...first.form!, inactivity_timeout_ms: 0 } }],
      ["activity-no-timeout", formQuestions[0]!],
      ["activity-legacy", { ...first, form: undefined }],
    ] as const) {
      api.retry(id, [field]);
      flush();
      api.custom(0, "untimed edit");
      expect(api.activity).toHaveLength(1);
    }
  } finally {
    dispose();
    for (const id of ["activity-before-validation", "activity-validation-retry", "activity-disabled-timeout", "activity-no-timeout", "activity-legacy"]) forgetAskDraft(id);
  }
});
