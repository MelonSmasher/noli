import { expect, test } from "bun:test";
import type { NativeSetting } from "@melonsmasher/noli-contracts";
import { nativeModelValue } from "./native-model-form";

test("fleet generation preferences never borrow an effective machine override", () => {
  const setting = { key: "temperature", value_type: "number", default: 0.5, global: 0.2, value: 0.9 } as NativeSetting;
  expect(nativeModelValue(setting, true)).toBe(0.2);
  expect(nativeModelValue(setting, false)).toBe(0.9);
  expect(nativeModelValue({ ...setting, global: null }, true)).toBe(0.5);
  expect(nativeModelValue({ ...setting, global: false, value: false }, true)).toBe(false);
});

test("structured native drafts preserve shape and never mutate snapshot values", () => {
  const setting = { key: "modelTags", value_type: "record", value: { work: ["model"] } } as NativeSetting;
  const draft = nativeModelValue(setting, false) as { work: string[] };
  draft.work.push("other");
  expect(setting.value).toEqual({ work: ["model"] });
  expect(nativeModelValue({ ...setting, value: null }, true)).toEqual({});
  expect(nativeModelValue({ key: "modelPresets", value_type: "array" } as NativeSetting, true)).toEqual([]);
});
