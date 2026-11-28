import { expect, test } from "bun:test";
import type { AskQuestion } from "@melonsmasher/noli-contracts";
import { askActivityAnswers, askAnswers, askDraft, askDraftKey, chooseAskOption, firstMissingAskQuestion, forgetAskDraft, hasAskDraftInput, rememberAskDraft, writeAskCustom } from "./ask-questions";

const questions: [AskQuestion, AskQuestion] = [
  { id: "features", header: "Features", question: "Which features?", multi: true, recommended: 0, options: [
    { label: "Fast, reliable", description: "Both matter", preview: "example" },
    { label: "Small", description: null, preview: null },
  ] },
  { id: "strategy", header: null, question: "Which strategy?", multi: false, recommended: 1, options: [
    { label: "First", description: null, preview: null },
    { label: "Second", description: null, preview: null },
  ] },
];

test("all-multi forms submit empty answers without selecting recommendations", () => {
  const multiQuestions = [questions[0], { ...questions[1], multi: true }];
  const draft = askDraft("ask-empty-multi", multiQuestions);
  expect(draft.features?.selected).toEqual([]);
  expect(draft.strategy?.selected).toEqual([]);
  expect(askAnswers(multiQuestions, draft)).toEqual([
    { id: "features", selected_options: [], custom_input: null },
    { id: "strategy", selected_options: [], custom_input: null },
  ]);
});

test("mixed forms allow empty multi answers but require a single choice or nonblank custom answer", () => {
  let draft = askDraft("ask-empty-mixed", questions);
  expect(draft.strategy?.selected).toEqual([]);
  expect(askAnswers(questions, draft)).toBeNull();
  draft = writeAskCustom(draft, questions[1], "   ");
  expect(askAnswers(questions, draft)).toBeNull();
  draft = writeAskCustom(draft, questions[1], "  My strategy  ");
  expect(askAnswers(questions, draft)).toEqual([
    { id: "features", selected_options: [], custom_input: null },
    { id: "strategy", selected_options: [], custom_input: "My strategy" },
  ]);
  draft = chooseAskOption(draft, questions[1], "First");
  expect(askAnswers(questions, draft)).toEqual([
    { id: "features", selected_options: [], custom_input: null },
    { id: "strategy", selected_options: ["First"], custom_input: null },
  ]);
});

test("empty submissions need a draft entry for every question and at least one question", () => {
  expect(askAnswers([questions[0]], {})).toBeNull();
  const draft = askDraft("ask-missing-draft", [questions[0]]);
  expect(askAnswers([{ ...questions[1], multi: true }, questions[0]], draft)).toBeNull();
  expect(askAnswers([], {})).toBeNull();
  expect(askAnswers([], draft)).toBeNull();
});

test("toggling the last multi choice off submits none and trims custom answers", () => {
  const multiQuestions = [questions[0]];
  let draft = askDraft("ask-toggle-none", multiQuestions);
  draft = chooseAskOption(draft, questions[0], "Fast, reliable");
  expect(askAnswers(multiQuestions, draft)).toEqual([
    { id: "features", selected_options: ["Fast, reliable"], custom_input: null },
  ]);
  draft = chooseAskOption(draft, questions[0], "Fast, reliable");
  expect(askAnswers(multiQuestions, draft)).toEqual([
    { id: "features", selected_options: [], custom_input: null },
  ]);
  draft = writeAskCustom(draft, questions[0], " \t\n ");
  expect(askAnswers(multiQuestions, draft)).toEqual([
    { id: "features", selected_options: [], custom_input: null },
  ]);
  draft = writeAskCustom(draft, questions[0], "  Another choice  ");
  expect(askAnswers(multiQuestions, draft)).toEqual([
    { id: "features", selected_options: [], custom_input: "Another choice" },
  ]);
});

test("multiple choices toggle independently, coexist with custom text, and serialize in option order without splitting labels", () => {
  let draft = askDraft("ask-multi", questions);
  draft = chooseAskOption(draft, questions[0], "Small");
  draft = chooseAskOption(draft, questions[0], "Fast, reliable");
  draft = writeAskCustom(draft, questions[0], "Also accessible");
  draft = chooseAskOption(draft, questions[1], "First");
  expect(askAnswers(questions, draft)?.[0]).toEqual({
    id: "features", selected_options: ["Fast, reliable", "Small"], custom_input: "Also accessible",
  });
  draft = chooseAskOption(draft, questions[0], "Small");
  expect(draft.features).toEqual({ selected: ["Fast, reliable"], custom: "Also accessible" });
  draft = chooseAskOption(draft, questions[0], "Fast, reliable");
  expect(askAnswers(questions, draft)?.[0]).toEqual({ id: "features", selected_options: [], custom_input: "Also accessible" });
});

test("single choice is exclusive with custom text and radio reselection never toggles off", () => {
  let draft = askDraft("ask-single", questions);
  draft = chooseAskOption(draft, questions[1], "First");
  draft = chooseAskOption(draft, questions[1], "Second");
  draft = chooseAskOption(draft, questions[1], "Second");
  expect(draft.strategy).toEqual({ selected: ["Second"], custom: "" });
  draft = writeAskCustom(draft, questions[1], "Alternative");
  expect(draft.strategy).toEqual({ selected: [], custom: "Alternative" });
  draft = chooseAskOption(draft, questions[1], "First");
  expect(draft.strategy).toEqual({ selected: ["First"], custom: "" });
});

test("drafts survive failed submissions and remounts, stay isolated by request, and clear on successful completion", () => {
  const id = "ask-remount";
  let draft = askDraft(id, questions);
  draft = chooseAskOption(draft, questions[0], "Small");
  draft = writeAskCustom(draft, questions[1], "Keep my draft");
  rememberAskDraft(id, draft);
  expect(askDraft(id, questions)).toEqual(draft);
  expect(askDraft("different-request", questions).features?.selected).toEqual([]);
  // If a question's options change, removed options do not become hidden answers.
  const changed = [{ ...questions[0], options: questions[0].options.slice(0, 1) }, questions[1]];
  expect(askDraft(id, changed).features?.selected).toEqual([]);
  expect(askDraft(id, changed).strategy?.custom).toBe("Keep my draft");
  forgetAskDraft(id);
  expect(askDraft(id, questions).strategy?.custom).toBe("");
});

test("missing-question guidance skips empty multi and advances only after a valid single answer", () => {
  const form = [...questions, { ...questions[1], id: "next" }];
  let draft = askDraft("ask-missing-single", form);
  expect(firstMissingAskQuestion(form, draft)).toBe(1);
  draft = writeAskCustom(draft, questions[1], " \t ");
  expect(firstMissingAskQuestion(form, draft)).toBe(1);
  draft = chooseAskOption(draft, questions[1], "Second");
  expect(firstMissingAskQuestion(form, draft)).toBe(2);
  draft = writeAskCustom(draft, form[2]!, "Custom answer");
  expect(firstMissingAskQuestion(form, draft)).toBe(-1);
  expect(firstMissingAskQuestion([questions[0]], {})).toBe(-1);
  expect(firstMissingAskQuestion([questions[1]], {})).toBe(0);
});

test("discard protection counts choices and all typed text but not untouched recommendations", () => {
  let draft = askDraft("ask-dirty", questions);
  expect(hasAskDraftInput(draft)).toBe(false);
  draft = chooseAskOption(draft, questions[0], "Small");
  expect(hasAskDraftInput(draft)).toBe(true);
  draft = chooseAskOption(draft, questions[0], "Small");
  expect(hasAskDraftInput(draft)).toBe(false);
  draft = writeAskCustom(draft, questions[1], " \t\n ");
  expect(hasAskDraftInput(draft)).toBe(true);
  rememberAskDraft("ask-dirty", draft);
  expect(hasAskDraftInput(askDraft("ask-dirty", questions))).toBe(true);
  expect(hasAskDraftInput(askDraft("other-owner-request", questions))).toBe(false);
  forgetAskDraft("ask-dirty");
});

test("draft namespaces isolate actual servers while retaining the same server request across reconnects", () => {
  const ownerRequest = "same-machine-scope-request";
  const original = askDraftKey("server-a", ownerRequest);
  let draft = askDraft(original, questions);
  draft = chooseAskOption(draft, questions[0], "Fast, reliable");
  draft = writeAskCustom(draft, questions[1], "Keep this server's answer");
  rememberAskDraft(original, draft);
  const replacement = askDraftKey("server-b", ownerRequest);
  expect(askDraft(replacement, questions).features?.selected).toEqual([]);
  expect(askDraft(replacement, questions).strategy?.custom).toBe("");
  expect(askDraft(askDraftKey(undefined, ownerRequest), questions).strategy?.custom).toBe("");
  expect(askDraft(askDraftKey("server-a", "different-owner-request"), questions).strategy?.custom).toBe("");
  const reconnected = askDraftKey("server-a", ownerRequest);
  expect(askDraft(reconnected, questions)).toEqual(draft);
  rememberAskDraft(replacement, writeAskCustom(askDraft(replacement, questions), questions[1], "Replacement answer"));
  forgetAskDraft(replacement);
  expect(askDraft(reconnected, questions)).toEqual(draft);
  forgetAskDraft(original);
});

const textQuestion: AskQuestion = {
  id: "details", header: "Details", question: "What should change?", multi: false, recommended: null, options: [],
  form: { required: false, custom: false, initial: [], custom_value: "", text: { value: "Initial details", placeholder: "Describe the change", multiline: true }, context: "Include relevant details.", error: null },
};

test("optional form text keeps raw whitespace and can clear its default to a valid empty answer", () => {
  const fields = [textQuestion];
  let draft = askDraft("form-optional-text", fields);
  expect(draft.details?.custom).toBe("Initial details");
  draft = writeAskCustom(draft, textQuestion, " \t\n  A paragraph\n ");
  expect(askAnswers(fields, draft)).toEqual([{ id: "details", selected_options: [], custom_input: " \t\n  A paragraph\n " }]);
  draft = writeAskCustom(draft, textQuestion, "");
  rememberAskDraft("form-optional-text", draft);
  expect(askAnswers(fields, askDraft("form-optional-text", fields))).toEqual([{ id: "details", selected_options: [], custom_input: "" }]);
  expect(firstMissingAskQuestion(fields, draft)).toBe(-1);
  draft = writeAskCustom(draft, textQuestion, " \t\n ");
  expect(askAnswers(fields, draft)?.[0]?.custom_input).toBe(" \t\n ");
  forgetAskDraft("form-optional-text");
});

test("required form text and required multi choices prevent incomplete submissions", () => {
  const text = { ...textQuestion, form: { ...textQuestion.form!, required: true } };
  const multi = { ...questions[0], form: { required: true, custom: false, initial: [], custom_value: "", text: null, context: null, error: null } };
  const fields = [text, multi];
  let draft = askDraft("form-required", fields);
  draft = writeAskCustom(draft, text, " \n ");
  expect(askAnswers(fields, draft)).toBeNull();
  expect(firstMissingAskQuestion(fields, draft)).toBe(0);
  draft = writeAskCustom(draft, text, "  Keep indentation\n");
  expect(askAnswers(fields, draft)).toBeNull();
  expect(firstMissingAskQuestion(fields, draft)).toBe(1);
  draft = chooseAskOption(draft, multi, "Small");
  expect(askAnswers(fields, draft)).toEqual([
    { id: "details", selected_options: [], custom_input: "  Keep indentation\n" },
    { id: "features", selected_options: ["Small"], custom_input: null },
  ]);
  draft = chooseAskOption(draft, multi, "Small");
  expect(askAnswers(fields, draft)).toBeNull();
  forgetAskDraft("form-required");
});

test("form choice defaults use only enabled labels, custom=false rejects custom text, and optional single choices clear", () => {
  const choice = { ...questions[1], form: { required: false, custom: false, initial: ["Second", "Disabled", "First"], custom_value: "", text: null, context: null, error: null } };
  let draft = askDraft("form-choice-default", [choice]);
  expect(draft.strategy).toEqual({ selected: ["Second"], custom: "" });
  expect(writeAskCustom(draft, choice, "Hidden answer")).toBe(draft);
  expect(chooseAskOption(draft, choice, "Disabled")).toBe(draft);
  expect(askAnswers([choice], { strategy: { selected: ["Second"], custom: "Stale custom" } })?.[0]?.custom_input).toBeNull();
  draft = chooseAskOption(draft, choice, "Second");
  expect(askAnswers([choice], draft)).toEqual([{ id: "strategy", selected_options: [], custom_input: null }]);
  rememberAskDraft("form-choice-default", draft);
  expect(askDraft("form-choice-default", [choice]).strategy?.selected).toEqual([]);
  forgetAskDraft("form-choice-default");
});

test("form defaults are seeded once and drafts remain authoritative across remounts and failed submits", () => {
  const id = "form-default-remount";
  const original = askDraft(id, [textQuestion]);
  const refreshed = { ...textQuestion, form: { ...textQuestion.form!, text: { ...textQuestion.form!.text!, value: "Replacement default" } } };
  expect(askDraft(id, [refreshed])).toEqual(original);
  const cleared = writeAskCustom(original, textQuestion, "");
  rememberAskDraft(id, cleared);
  // Creating an outgoing answer does not consume the draft; failures leave it recoverable.
  expect(askAnswers([textQuestion], cleared)?.[0]?.custom_input).toBe("");
  expect(askDraft(id, [refreshed])).toEqual(cleared);
  forgetAskDraft(id);
  expect(askDraft(id, [refreshed]).details?.custom).toBe("Replacement default");
  forgetAskDraft(id);
});

test("a recreated native validation request seeds all retried values including raw custom choices", () => {
  const choice = { ...questions[0], form: { required: false, custom: true, initial: ["Small"], custom_value: "  Another choice\n", text: null, context: null, error: "Choose a supported value." } };
  const text = { ...textQuestion, form: { ...textQuestion.form!, text: { ...textQuestion.form!.text!, value: "  Retried text\n" }, error: "Use a longer answer." } };
  const draft = askDraft("form-native-retry", [choice, text]);
  expect(askAnswers([choice, text], draft)).toEqual([
    { id: "features", selected_options: ["Small"], custom_input: "  Another choice\n" },
    { id: "details", selected_options: [], custom_input: "  Retried text\n" },
  ]);
  forgetAskDraft("form-native-retry");
});

test("activity serializes incomplete required controls and literal whitespace in question order", () => {
  const text = { ...textQuestion, form: { ...textQuestion.form!, required: true, inactivity_timeout_ms: 1000 } };
  const choice = { ...questions[0], form: { required: true, custom: true, initial: [], custom_value: "", text: null, context: null, error: null } };
  const fields = [text, choice];
  const id = "form-partial-activity";
  let draft = askDraft(id, fields);
  try {
    draft = writeAskCustom(draft, text, " \t\n ");
    draft = writeAskCustom(draft, choice, " \n ");
    expect(askAnswers(fields, draft)).toBeNull();
    expect(askActivityAnswers(fields, draft)).toEqual([
      { id: "details", selected_options: [], custom_input: " \t\n " },
      { id: "features", selected_options: [], custom_input: " \n " },
    ]);
    draft = chooseAskOption(draft, choice, "Small");
    draft = chooseAskOption(draft, choice, "Fast, reliable");
    const partial = askActivityAnswers(fields, draft);
    expect(partial[1]).toEqual({ id: "features", selected_options: ["Fast, reliable", "Small"], custom_input: " \n " });
    rememberAskDraft(id, draft);
    expect(askDraft(id, fields)).toEqual(draft);
    expect(askAnswers(fields, draft)).toBeNull();
  } finally { forgetAskDraft(id); }
});
