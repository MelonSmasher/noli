import { ANY_ACCOUNT_DRIVERS, ProviderDriverKind, ProviderInstanceId } from "@noli/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  resolveAppOwnedSubagentDisplay,
  subagentCardDetail,
  subagentCardPreview,
  subagentDetailPreview,
} from "./subagentDisplay.js";

describe("resolveAppOwnedSubagentDisplay", () => {
  const launch = ProviderInstanceId.make("account-launch");
  const current = ProviderInstanceId.make("account-current");
  const agent = {
    driver: ProviderDriverKind.make("codex"),
    providerInstanceId: launch,
    model: "original",
    modelSelection: { instanceId: launch, model: "original" },
  };

  it.each(ANY_ACCOUNT_DRIVERS)(
    "follows the current %s account without changing the pick",
    (driver) => {
      const providers = [{ instanceId: current, driver }];
      const pick = {
        instanceId: ProviderInstanceId.make(driver),
        model: "updated",
        options: [{ id: "reasoningEffort", value: "high" }],
      };
      const child = { providerInstanceId: current, modelSelection: pick };
      expect(resolveAppOwnedSubagentDisplay(agent, child, providers)).toMatchObject({
        providerInstanceId: current,
        model: "updated",
        modelSelection: { ...pick, instanceId: current },
      });
      expect(pick.instanceId).toBe(driver);
    },
  );

  it("respects a pin and uses the projected account only while the shell is missing", () => {
    const resolve = (providerInstanceId: ProviderInstanceId, instanceId: ProviderInstanceId) =>
      resolveAppOwnedSubagentDisplay(
        agent,
        {
          providerInstanceId,
          modelSelection: { instanceId, model: "model" },
        },
        [],
      );
    expect(resolveAppOwnedSubagentDisplay(agent, null, [])).toMatchObject(agent);
    expect(resolve(launch, current).providerInstanceId).toBe(current);
    const pending = ProviderInstanceId.make("codex");
    expect(resolve(pending, pending).providerInstanceId).toBe(pending);
  });

  it("uses the projected driver only for the same account while the catalog is missing", () => {
    const pick = {
      instanceId: ProviderInstanceId.make("codex"),
      model: "updated",
      options: [{ id: "reasoningEffort", value: "high" }],
    };
    const child = { providerInstanceId: launch, modelSelection: pick };
    expect(resolveAppOwnedSubagentDisplay(agent, child, undefined)).toMatchObject({
      driver: agent.driver,
      model: pick.model,
      modelSelection: { ...pick, instanceId: launch },
    });
    expect(
      resolveAppOwnedSubagentDisplay(agent, { ...child, providerInstanceId: current }, undefined),
    ).toMatchObject({
      driver: undefined,
      model: null,
      modelSelection: null,
    });
  });

  it("never attributes saved model options to another driver", () => {
    const child = {
      providerInstanceId: current,
      modelSelection: {
        instanceId: ProviderInstanceId.make("codex"),
        model: "saved",
        options: [{ id: "reasoningEffort", value: "high" }],
      },
    };
    const fallback = { instanceId: current, driver: ProviderDriverKind.make("claudeAgent") };
    expect(resolveAppOwnedSubagentDisplay(agent, child, [fallback])).toMatchObject({
      providerInstanceId: current,
      driver: fallback.driver,
      model: null,
      modelSelection: null,
    });
    const matched = {
      ...agent,
      providerInstanceId: current,
      driver: fallback.driver,
      modelSelection: { instanceId: current, model: "fallback" },
      model: "fallback",
    };
    expect(resolveAppOwnedSubagentDisplay(matched, child, [])).toMatchObject(matched);
  });
});

describe("subagentDetailPreview", () => {
  it("prefers progress for live work and results for settled work", () => {
    const details = { progress: "Reading files", result: "Found two\n  problems" };
    expect(subagentDetailPreview({ ...details, status: "running" })).toBe("Reading files");
    expect(subagentDetailPreview({ ...details, status: "completed" })).toBe("Found two problems");
    expect(
      subagentDetailPreview({ status: "failed", progress: "Last progress", result: " " }),
    ).toBe("Last progress");
    expect(subagentDetailPreview({ status: "pending" })).toBeNull();
  });

  it("cuts long previews without splitting a grapheme", () => {
    const preview = (prefix: string, grapheme: string) =>
      subagentDetailPreview({
        status: "running",
        progress: `${prefix}${grapheme}${"x".repeat(9)}`,
      });
    expect(preview("a".repeat(278), "🇺🇸")).toBe(`${"a".repeat(278)}…`);
    expect(preview("a".repeat(276), "👩‍💻")).toBe(`${"a".repeat(276)}…`);
    expect(preview("a".repeat(279), "e\u0301")).toBe(`${"a".repeat(279)}…`);
  });
});

describe("subagent card text", () => {
  it("drops Markdown syntax and keeps the words", () => {
    const result =
      "Summary.\n\n## Follow-up\n**Result:** fixed *all* of `snake_case`\n- see [docs](https://a.dev)";
    const text = "Summary. Follow-up Result: fixed all of snake_case see docs";
    expect(subagentCardDetail(result)).toBe(text);
    expect(subagentCardPreview({ status: "completed", result })).toBe(text);
    expect(subagentCardPreview({ status: "running", progress: "_Reading_ files" })).toBe(
      "Reading files",
    );
  });

  it("keeps characters that are not Markdown syntax", () => {
    for (const literal of [
      "The parser treats # as a comment marker.",
      "Issue #12: 2 * 3 * 4 = 24 and a*b*c",
      "Matched src/**/*.ts and test/**/*.ts, then *.ts,*.js",
      "Renamed my_var_name in __init__.py and _private_ones",
    ]) {
      expect(subagentCardDetail(literal)).toBe(literal);
      expect(subagentCardPreview({ status: "completed", result: literal })).toBe(literal);
    }
    expect(subagentCardDetail("**Added** `__init__.py` under `src/**/*.ts`")).toBe(
      "Added __init__.py under src/**/*.ts",
    );
  });

  it("hides the placeholder a child task ends with", () => {
    const result = "Child task ended with status completed";
    expect(subagentCardDetail(result)).toBeNull();
    expect(subagentCardPreview({ status: "completed", result })).toBeNull();
  });
});
