// Adapt the selected SDK's form surface to its existing RPC ask-dialog transport.
// OMP owns parsing, validation and values; the adapter owns resettable idle timers.
type Span = { text: string };
type TextField = { kind: "text"; name: string; value: string; placeholder: string; multiline: boolean; required: boolean };
type ChoiceField = { kind: "choice"; name: string; multi: boolean; other: boolean; required: boolean; options: { value: string; label: Span[]; checked: boolean; disabled: boolean }[] };
type Field = TextField | ChoiceField;
type Form = { fields: Field[] };
type Data = Record<string, string | number | string[]>;
type Result = { data: Data; timedOut?: boolean };
type Options = { signal?: AbortSignal; timeout?: number; onTimeout?: () => void; onAbandon?: (result: Result) => void };
type Question = {
  id: string; question: string; header: null; options: { label: string }[]; multi: boolean; recommended: null;
  form: { required: boolean; custom: boolean; custom_value: string; initial: string[]; text: { value: string; placeholder: string; multiline: boolean } | null; context: string | null; error: string | null; inactivity_timeout_ms?: number };
};
type Answer = { id: string; selectedOptions: string[]; customInput?: string; timedOut?: boolean };
type UI = {
  askDialog?: (questions: Question[], options?: Options) => Promise<{ kind: string; results?: Answer[] } | undefined>;
  formDialog?: (html: string, options?: Options) => Promise<Result | undefined>;
};
type Native = {
  parseHtmlForm(html: string): Form;
  spansText(spans: Span[]): string;
  defaultFormData(form: Form): Data;
  fieldQuestions(form: Form): Map<Field, string>;
  fieldContexts(form: Form): Map<Field, string>;
  fieldError(field: Field, value: Data[string] | undefined): string | undefined;
  choiceValue(field: ChoiceField, checked: ReadonlySet<number>, other?: string): Data[string] | undefined;
  textValue(field: TextField, text: string): Data[string];
  disambiguateDisplayLabels(labels: string[], reserved: readonly string[]): string[];
};

export async function formRuntime(root: string): Promise<Native | undefined> {
  // Older OMPs have only the legacy ask schema. Do not replace their native UI.
  let parse: string;
  try { parse = Bun.resolveSync("@oh-my-pi/pi-tui/html-form/parse", root); }
  catch (error) {
    const code = (error as { code?: string }).code;
    if (code === "ERR_MODULE_NOT_FOUND" || code === "MODULE_NOT_FOUND") return undefined;
    throw error;
  }
  const [parser, data, labels] = await Promise.all([
    import(parse),
    import(Bun.resolveSync("@oh-my-pi/pi-tui/html-form/data", root)),
    import(Bun.resolveSync("@oh-my-pi/pi-tui/render/render-utils", root)),
  ]);
  return { ...parser, ...data, disambiguateDisplayLabels: labels.disambiguateDisplayLabels };
}

export function attachFormDialog(ui: UI, native: Native): void {
  if (ui.formDialog) return;
  // Handler-scoped UI proxies snapshot dialog methods before RPC negotiation.
  // Resolve through the invocation receiver, not the startup callback's proxy.
  ui.formDialog = async function (this: UI, html, options = {}) {
    if (!this.askDialog) throw new Error("The Noli host has not enabled structured questions.");
    if (options.signal?.aborted) return undefined;
    const form = native.parseHtmlForm(html);
    const fields = form.fields.filter(field => field.name);
    if (!fields.length) throw new Error("The form has no named controls.");
    const data = native.defaultFormData(form);
    const names = native.disambiguateDisplayLabels(fields.map(field => field.name), []);
    const questions = native.fieldQuestions(form);
    const contexts = native.fieldContexts(form);
    const rows = fields.map((field, index) => {
      const enabled = field.kind === "choice" ? field.options.flatMap((option, i) => option.disabled ? [] : [{ index: i, label: native.spansText(option.label).replace(/\s+/g, " ").trim() || option.value }]) : [];
      const labels = native.disambiguateDisplayLabels(enabled.map(option => option.label), []);
      const selected = new Set<number>();
      if (field.kind === "choice") for (const option of enabled) {
        if (!field.options[option.index]!.checked) continue;
        selected.add(option.index);
        if (!field.multi) break;
      }
      return {
        field, enabled, labels, selected,
        custom: field.kind === "text" ? field.value : "",
        question: {
          id: names[index]!, question: questions.get(field) ?? field.name, header: null,
          options: labels.map(label => ({ label })), multi: field.kind === "choice" && field.multi, recommended: null,
          form: { required: field.required, custom: field.kind === "text" || field.other, custom_value: "", initial: [],
            text: field.kind === "text" ? { value: field.value, placeholder: field.placeholder, multiline: field.multiline } : null,
            context: contexts.get(field) || null, error: null },
        } as Question,
      };
    });
    const timeout = options.timeout !== undefined && options.timeout > 0 ? options.timeout : undefined;
    rows[0]!.question.form.inactivity_timeout_ms = timeout;
    // RPC ask has a fixed deadline and cannot observe editing. The host retains
    // the current draft and resets its form timer on input, including retries.
    for (;;) {
      if (options.signal?.aborted) return undefined;
      for (const row of rows) {
        row.question.form.initial = row.enabled.flatMap((option, i) => row.selected.has(option.index) ? [row.labels[i]!] : []);
        row.question.form.custom_value = row.field.kind === "choice" ? row.custom : "";
        if (row.question.form.text) row.question.form.text.value = row.custom;
      }
      let nativeTimedOut = false;
      const reply = await this.askDialog(rows.map(row => row.question), {
        ...options,
        timeout: undefined,
        onTimeout: () => { nativeTimedOut = true; options.onTimeout?.(); },
      });
      if (options.signal?.aborted) return undefined;
      // Native ask's timeout chooses a legacy first-option default; forms must
      // instead keep their own checked/prefilled values, including empty fields.
      if (nativeTimedOut || reply?.results?.some(answer => answer.timedOut)) return { data, timedOut: true };
      if (!reply || reply.kind !== "submit") return undefined;
      if (reply.results?.length !== rows.length) throw new Error("The form answer does not match its questions.");
      let invalid = false;
      let timedOut = false;
      for (let index = 0; index < rows.length; index++) {
        const row = rows[index]!;
        const answer = reply.results[index]!;
        if (answer.id !== row.question.id) throw new Error("The form answer belongs to a different question.");
        // Only the adapter encodes this string, at the RPC boundary. JSON protects
        // leading/trailing whitespace from native askDialog's legacy trim().
        const decoded: unknown = answer.customInput === undefined ? "" : JSON.parse(answer.customInput);
        const expired = typeof decoded === "object" && decoded !== null && "noli_form_timeout" in decoded && decoded.noli_form_timeout === true;
        const custom = expired && "custom_input" in decoded ? decoded.custom_input : decoded;
        const selected = expired && "selected_options" in decoded ? decoded.selected_options : answer.selectedOptions;
        if (typeof custom !== "string" || !Array.isArray(selected) || selected.some(label => typeof label !== "string")) throw new Error("The form answer must contain text and option labels.");
        if (index === 0) timedOut = expired;
        else if (timedOut !== expired) throw new Error("The form timeout must cover every question.");
        row.custom = custom;
        row.selected = new Set(selected.map(label => {
          const option = row.enabled[row.labels.indexOf(label)];
          if (!option) throw new Error("The form answer contains an unknown choice.");
          return option.index;
        }));
        const value = row.field.kind === "text" ? native.textValue(row.field, custom) : native.choiceValue(row.field, row.selected, custom);
        if (value === undefined) delete data[row.field.name];
        else Object.defineProperty(data, row.field.name, { value, writable: true, enumerable: true, configurable: true });
        row.question.form.error = native.fieldError(row.field, value) ?? null;
        invalid ||= row.question.form.error !== null;
      }
      if (timedOut) {
        options.onTimeout?.();
        return { data, timedOut: true };
      }
      if (!invalid) return { data };
    }
  };
}

type Context = { hasUI: boolean; ui: UI; agent: { kind: string } };
type API = { on(event: string, handler: (event: unknown, context: Context) => void): void };

export default async function askForms(api: API): Promise<void> {
  const root = process.env.NOLI_OMP_SDK_ROOT;
  if (!root) return;
  const native = await formRuntime(root);
  if (!native) return;
  const adopt = (_event: unknown, context: Context) => {
    if (context.hasUI && context.agent.kind === "main") attachFormDialog(context.ui, native);
  };
  // The RPC tool and extension contexts proxy the same UI object. Adoption only
  // supplies a missing UI method; it never replaces a tool or rewrites a prompt.
  for (const event of ["session_start", "session_switch", "session_branch", "tool_call"]) api.on(event, adopt);
}
