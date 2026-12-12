import { describe, expect, it, vi } from "vite-plus/test";

import {
  collectComposerModelMentions,
  formatComposerModelMention,
  rankComposerModelMentions,
} from "./composerModelMentions.ts";

const models = [
  { id: "traex:gpt", name: "GPT-6.1", driverKind: "codex", providerDisplayName: "Traex" },
  {
    id: "relay:traex-gpt",
    name: "GPT-6.1",
    subProvider: "Traex",
    driverKind: "relay",
    providerDisplayName: "Relay",
  },
  {
    id: "relay:opus",
    name: "Claude Opus 5.5",
    subProvider: "Anthropic",
    driverKind: "relay",
    providerDisplayName: "Relay",
  },
  {
    id: "claude:opus",
    name: "Claude Opus 5.5",
    driverKind: "claudeAgent",
    providerDisplayName: "Claude",
  },
];

function rank(query: string): string[] {
  return rankComposerModelMentions(models, query, (model) => model).map((model) => model.id);
}

describe("rankComposerModelMentions", () => {
  it.each([""])("offers no models for a bare or separator-only @%s", (query) => {
    expect(rank(query)).toEqual([]);
  });

  it("finds a model under every provider that serves it", () => {
    expect(rank("gpt").toSorted()).toEqual(["relay:traex-gpt", "traex:gpt"]);
  });

  it("matches accents by meaning, not encoding, and keeps marks inside words", () => {
    const accented = [
      { id: "cafe", name: "Caf\u00e9 Pro", driverKind: "relay", providerDisplayName: "Relay" },
      // x + combining diaeresis has no precomposed form, so the mark stays inside the word.
      { id: "xyz", name: "X\u0308yz", driverKind: "relay", providerDisplayName: "Relay" },
    ];
    const rankAccented = (query: string) =>
      rankComposerModelMentions(accented, query, (model) => model).map((model) => model.id);
    expect(rankAccented("cafe\u0301")).toEqual(["cafe"]);
    expect(rankAccented("yz")).toEqual([]);
  });

  it("splits words a mention joins with :, / or -", () => {
    expect(rank("relay:traex")).toEqual(["relay:traex-gpt"]);
    expect(rank("relay/gpt")).toEqual(["relay:traex-gpt"]);
    expect(rank("relay-gpt")).toEqual(["relay:traex-gpt"]);
  });

  it.each(["g", "pus"])("does not offer models whose words only contain @%s", (query) => {
    expect(rank(query)).toEqual([]);
  });
});

describe("collectComposerModelMentions", () => {
  it("reads back what formatComposerModelMention writes, inside prose", () => {
    const text = `use ${formatComposerModelMention("relay", "anthropic/opus")}, then model:codex/gpt-5.4.`;
    expect(collectComposerModelMentions(text)).toEqual([
      {
        instanceId: "relay",
        model: "anthropic/opus",
        source: "model:relay/anthropic/opus",
        start: 4,
        end: 30,
      },
      { instanceId: "codex", model: "gpt-5.4", source: "model:codex/gpt-5.4", start: 37, end: 56 },
    ]);
  });

  it.each([
    ["(model:codex/gpt-6.1).", ["codex/gpt-6.1"]],
    ["(model:codex/GPT-6.1-Sol[1m]).", ["codex/GPT-6.1-Sol[1m]"]],
    ["[model:codex/gpt-5.4](https://example.com)", ["codex/gpt-5.4"]],
    ["(model:codex/gpt-5.4)(fast)", ["codex/gpt-5.4"]],
    ["(model:codex/gpt-5.4)[1]", ["codex/gpt-5.4"]],
  ])("bounds the reference in %s", (text, expected) => {
    const { mentions, rescans } = (() => {
      using split = vi.spyOn(String.prototype, "split");
      const mentions = collectComposerModelMentions(text);
      return { mentions, rescans: split.mock.calls.length };
    })();
    expect(mentions.map(({ instanceId, model }) => `${instanceId}/${model}`)).toEqual(expected);
    expect(rescans).toBeLessThanOrEqual(expected.length * 4);
  });
});
