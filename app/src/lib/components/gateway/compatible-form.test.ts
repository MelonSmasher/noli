import { expect, test } from "bun:test";
import { newCompatibleModel, optionalLimit, validateCompatible } from "./compatible-form";

test("blank model limits remain unknown and numeric limits reject fractional or nonpositive values", () => {
  expect(optionalLimit(" ")).toBeNull();
  expect(optionalLimit("8192")).toBe(8192);
  for (const value of ["0", "-1", "1.5", "NaN", "Infinity", "9007199254740992"]) expect(() => optionalLimit(value)).toThrow();
});

test("compatible endpoint forms reject duplicate profiles and embedded credentials", () => {
  const model = newCompatibleModel(); model.id = "local/model";
  expect(() => validateCompatible([{ base_url: "http://localhost:8080/v1", models: [model] }])).not.toThrow();
  expect(() => validateCompatible([{ base_url: "https://user:secret@example.test/v1", models: [model] }])).toThrow();
  expect(() => validateCompatible([{ base_url: "https://example.test/v1", models: [model] }, { base_url: "https://example.test/v1/", models: [] }])).toThrow();
  expect(() => validateCompatible([{ base_url: "https://example.test/v1", models: [model, model] }])).toThrow();
});

test("reasoning budgets require exact declared range and cannot mix upstream level encoding", () => {
  const model = newCompatibleModel(); model.id = "reasoner";
  model.capabilities.reasoning = true;
  model.capabilities.efforts = ["low", "high"];
  model.capabilities.effort_mapping = { levels: { low: { Budget: 1024 }, high: { Budget: 4096 } }, budget_range: [1024, 4096] };
  const endpoints = [{ base_url: "http://localhost:8080/v1", models: [model] }];
  expect(() => validateCompatible(endpoints)).not.toThrow();
  model.capabilities.effort_mapping.levels.high = { Budget: 4097 };
  expect(() => validateCompatible(endpoints)).toThrow();
  model.capabilities.effort_mapping.levels.high = { Level: "high" };
  expect(() => validateCompatible(endpoints)).toThrow();
  model.capabilities.effort_mapping.levels.high = { Budget: 4096.5 };
  expect(() => validateCompatible(endpoints)).toThrow();
  delete model.capabilities.effort_mapping.levels.high;
  expect(() => validateCompatible(endpoints)).toThrow();
});
