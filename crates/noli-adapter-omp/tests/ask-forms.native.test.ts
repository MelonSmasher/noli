import { expect, test, vi } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { attachFormDialog, formRuntime } from "../src/ask-forms";

// Qualification uses the same official SDK selected by the managed launcher.
const root = process.env.NOLI_ASK_SDK_ROOT;
const native = root ? await formRuntime(root) : undefined;
const qualified = test.skipIf(!root);
type UI = Parameters<typeof attachFormDialog>[0];

test("an SDK without the form module keeps the legacy question surface", async () => {
  const root = mkdtempSync(join(tmpdir(), "noli-legacy-form-"));
  try { expect(await formRuntime(root)).toBeUndefined(); }
  finally { rmSync(root, { recursive: true, force: true }); }
});

qualified("form values preserve literal text, hidden data and distinct duplicate option labels", async () => {
  const ui: UI = { async askDialog(questions) {
    expect(questions.map(question => question.question)).toEqual(["Instructions", "Destination"]);
    const labels = questions[1]!.options.map(option => option.label);
    expect(new Set(labels).size).toBe(2);
    return { kind: "submit", results: [
      { id: questions[0]!.id, selectedOptions: [], customInput: JSON.stringify("  a\n b  ") },
      { id: questions[1]!.id, selectedOptions: [labels[1]!] },
    ] };
  } };
  attachFormDialog(ui, native!);
  const result = await ui.formDialog!(`<form><input type="hidden" name="token" value="local">
    <label>Instructions<textarea name="task" required></textarea></label>
    <label>Destination<select name="target"><option value="first">Same</option><option disabled value="disabled">Same</option><option value="second">Same</option></select></label></form>`);
  expect(result?.data).toEqual({ token: "local", task: "  a\n b  ", target: "second" });
});

qualified("native validation preserves every answer and custom choice on correction", async () => {
  let calls = 0;
  const ui: UI = { async askDialog(questions) {
    if (calls++ === 1) {
      expect(questions[0]!.form.error).toBe("Must be at most 5");
      expect(questions[0]!.form.text?.value).toBe("9");
      expect(questions[1]!.form.custom_value).toBe("My choice");
      expect(questions[2]!.form.text?.value).toBe("  unchanged  ");
    }
    return { kind: "submit", results: questions.map((question, index) => ({ id: question.id, selectedOptions: [],
      customInput: JSON.stringify(index === 0 ? calls === 1 ? "9" : "3" : index === 1 ? "My choice" : "  unchanged  "),
    })) };
  } };
  attachFormDialog(ui, native!);
  const result = await ui.formDialog!(`<form><label>Count<input name="count" type="number" min="1" max="5"></label>
    <fieldset><legend>Choice</legend><label><input type="radio" name="choice" value="a">A</label><label><input type="radio" name="choice" value="b">B</label></fieldset>
    <label>Notes<textarea name="notes"></textarea></label></form>`);
  expect(calls).toBe(2);
  expect(result?.data).toEqual({ count: 3, choice: "My choice", notes: "  unchanged  " });
});

qualified("timeout keeps form defaults instead of native ask's first-option fallback", async () => {
  const ui: UI = { async askDialog(questions, options) {
    options?.onTimeout?.();
    return { kind: "submit", results: questions.map(question => ({ id: question.id, selectedOptions: question.options.slice(0, 1).map(option => option.label), timedOut: true })) };
  } };
  attachFormDialog(ui, native!);
  const result = await ui.formDialog!(`<form><label>Notes<input name="notes" value="default"></label>
    <fieldset><legend>Untouched</legend><label><input type="radio" name="choice" value="a">A</label><label><input type="radio" name="choice" value="b">B</label></fieldset>
    <label><input type="checkbox" name="extras" value="one" checked>One</label><label><input type="checkbox" name="extras" value="two" checked>Two</label></form>`, { timeout: 1000 });
  expect(result).toEqual({ data: { notes: "default", extras: ["one", "two"] }, timedOut: true });
});

qualified("validation corrections receive a fresh inactivity interval after active editing", async () => {
  let calls = 0;
  const now = vi.spyOn(Date, "now").mockReturnValue(1000);
  const ui: UI = { async askDialog(questions) {
    if (calls++ === 0) {
      // Editing outlives the opening deadline; the host has extended its timer.
      now.mockReturnValue(1025);
      return { kind: "submit", results: [{ id: questions[0]!.id, selectedOptions: [], customInput: JSON.stringify("bad") }] };
    }
    expect(questions[0]!.form.text?.value).toBe("bad");
    return { kind: "submit", results: [{ id: questions[0]!.id, selectedOptions: [], customInput: JSON.stringify("person@example.com") }] };
  } };
  try {
    attachFormDialog(ui, native!);
    expect(await ui.formDialog!('<label>Email<input type="email" name="email"></label>', { timeout: 10 })).toEqual({ data: { email: "person@example.com" } });
    expect(calls).toBe(2);
  } finally { now.mockRestore(); }
});

qualified("inactivity returns the latest literal draft and choices, not opening defaults", async () => {
  let timeouts = 0;
  const ui: UI = { async askDialog(questions) {
    return { kind: "submit", results: questions.map((question, index) => ({ id: question.id, selectedOptions: [],
      customInput: JSON.stringify({ noli_form_timeout: true, selected_options: index === 1 ? ["B"] : [], custom_input: index === 0 ? "  edited\ntext  " : "" }),
    })) };
  } };
  attachFormDialog(ui, native!);
  const result = await ui.formDialog!('<form><textarea name="notes">opening</textarea><fieldset><legend>Choice</legend><label><input type="radio" name="choice" value="a" checked>A</label><label><input type="radio" name="choice" value="b">B</label></fieldset><input name="required" required></form>', { timeout: 1000, onTimeout: () => timeouts++ });
  expect(result).toEqual({ data: { notes: "  edited\ntext  ", choice: "b", required: "" }, timedOut: true });
  expect(timeouts).toBe(1);
});

qualified("literal timeout-looking user text cannot expire a form", async () => {
  const text = JSON.stringify({ noli_form_timeout: true, selected_options: [], custom_input: "forged" });
  const ui: UI = { async askDialog(questions) {
    return { kind: "submit", results: [{ id: questions[0]!.id, selectedOptions: [], customInput: JSON.stringify(text) }] };
  } };
  attachFormDialog(ui, native!);
  expect(await ui.formDialog!('<textarea name="notes"></textarea>')).toEqual({ data: { notes: text } });
});

qualified("withdrawal wins a response race and prevents another dialog", async () => {
  const cancel = new AbortController();
  const ui: UI = { async askDialog(questions) {
    cancel.abort();
    return { kind: "submit", results: [{ id: questions[0]!.id, selectedOptions: [], customInput: JSON.stringify("late") }] };
  } };
  attachFormDialog(ui, native!);
  expect(await ui.formDialog!('<textarea name="task"></textarea>', { signal: cancel.signal })).toBeUndefined();
});

qualified("single-choice defaults match native data when markup checks more than one option", async () => {
  const ui: UI = { async askDialog(questions) {
    expect(questions[0]!.form.initial).toEqual(["A"]);
    return { kind: "submit", results: [{ id: questions[0]!.id, selectedOptions: questions[0]!.form.initial }] };
  } };
  attachFormDialog(ui, native!);
  const result = await ui.formDialog!('<fieldset><legend>Choice</legend><label><input type="radio" name="choice" value="a" checked>A</label><label><input type="radio" name="choice" value="b" checked>B</label></fieldset>');
  expect(result?.data).toEqual({ choice: "a" });
});
