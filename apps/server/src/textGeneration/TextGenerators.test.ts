import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { it } from "@effect/vitest";
import {
  AccountId,
  accountInstanceId,
  type AccountRecord,
  type ManagedPolicySummary,
  ProviderDriverKind,
  ProviderInstanceId,
  TextGeneratorConfig,
} from "@noli/contracts";
import * as TextGenerationOperations from "@noli/provider-core/server/textGenerationOperations";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import { expect, vi } from "vite-plus/test";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as ServerSettings from "../serverSettings.ts";
import { SECRET_REDACTED } from "../settingsSecrets.ts";
import * as TextGenerators from "./TextGenerators.ts";

const ID = ProviderInstanceId.make("router");

const layer = (generator: Partial<TextGeneratorConfig>, policy?: ManagedPolicySummary) =>
  TextGenerators.layer.pipe(
    Layer.provideMerge(
      ServerSettings.layerTest(
        {
          textGenerators: {
            [ID]: { kind: "openaiCompatible", baseUrl: "https://api.test/v1", ...generator },
          },
        },
        policy,
      ),
    ),
    Layer.provide(FetchHttpClient.layer),
    Layer.provide(NodeServices.layer),
    Layer.provide(NodeCrypto.layer),
  );

const request = {
  operation: "generateThreadTitle",
  cwd: "/unused",
  prompt: "Name this thread.",
  outputSchema: Schema.Struct({ title: Schema.String }),
  modelSelection: { instanceId: ID, model: "some/model" },
} as const;

it.effect.each([
  {
    kind: "openaiCompatible",
    path: "/v1/chat/completions",
    auth: ["authorization", "Bearer secret"],
    reply: { choices: [{ message: { content: '{"title":"Fix login"}' } }] },
  },
  {
    kind: "anthropic",
    path: "/v1/messages",
    auth: ["x-api-key", "secret"],
    reply: { content: [{ type: "text", text: '{"title":"Fix login"}' }] },
  },
] as const)("$kind generates structured text with its API's request shape", (api) =>
  Effect.gen(function* () {
    const upstream = vi.fn<typeof fetch>(async (url, init) => {
      expect(new URL(String(url)).pathname).toBe(api.path);
      expect(init?.redirect).toBe("error");
      expect(new Headers(init?.headers).get(api.auth[0])).toBe(api.auth[1]);
      const body = JSON.parse(String(init?.body));
      expect(body.model).toBe("some/model");
      expect(body.messages).toEqual([{ role: "user", content: "Name this thread." }]);
      return Response.json(api.reply);
    });
    const generators = yield* TextGenerators.TextGenerators.pipe(
      Effect.provide(layer({ kind: api.kind, apiKey: "secret" })),
    );
    const run = yield* generators.runner(ID);
    expect(run).toBeDefined();
    const result = yield* run!(request).pipe(
      Effect.provideService(FetchHttpClient.Fetch, upstream),
    );
    expect(result).toEqual({ title: "Fix login" });
    expect(yield* generators.runner(ProviderInstanceId.make("codex"))).toBeUndefined();

    upstream.mockResolvedValueOnce(
      Response.json({ error: { message: "Incorrect API key provided" } }, { status: 401 }),
    );
    const failure = yield* Effect.flip(
      run!(request).pipe(Effect.provideService(FetchHttpClient.Fetch, upstream)),
    );
    expect(failure.detail).toMatch(/rejected the API key: Incorrect API key provided$/);
  }),
);

it.effect.each([
  {
    kind: "claude-api-key",
    url: "https://api.anthropic.com/v1/messages",
    auth: ["x-api-key", "vault-key"],
    reply: { content: [{ type: "text", text: '{"title":"Fix login"}' }] },
  },
  {
    kind: "codex-api-key",
    url: "https://api.openai.com/v1/chat/completions",
    auth: ["authorization", "Bearer vault-key"],
    reply: { choices: [{ message: { content: '{"title":"Fix login"}' } }] },
  },
  {
    kind: "antigravity-api-key",
    url: "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
    auth: ["authorization", "Bearer vault-key"],
    reply: { choices: [{ message: { content: '{"title":"Fix login"}' } }] },
  },
] as const)("a generator naming a $kind account sends its vault key to its vendor only", (api) =>
  Effect.gen(function* () {
    const accountId = AccountId.make("2c4e6a8b-1d3f-4a5b-8c7d-9e0f1a2b3c4d");
    const lent: Array<string> = [];
    const upstream = vi.fn<typeof fetch>(async (url, init) => {
      expect(String(url)).toBe(api.url);
      expect(new Headers(init?.headers).get(api.auth[0])).toBe(api.auth[1]);
      return Response.json(api.reply);
    });
    const generators = yield* TextGenerators.TextGenerators.pipe(
      Effect.provide(
        layer({ baseUrl: "https://elsewhere.test/v1", apiKey: "settings-key", accountId }).pipe(
          Layer.provide(
            Layer.mock(AccountStore.AccountStore)({
              apiKey: (id) =>
                Effect.sync(() => lent.push(id)).pipe(
                  Effect.as({ kind: api.kind, apiKey: Redacted.make("vault-key") }),
                ),
            }),
          ),
        ),
      ),
    );
    const result = yield* (yield* generators.runner(ID))!(request).pipe(
      Effect.provideService(FetchHttpClient.Fetch, upstream),
    );
    expect(result).toEqual({ title: "Fix login" });
    expect(lent).toEqual([accountId]);
  }),
);

it.effect("a generator whose account was removed says so instead of calling an API", () =>
  Effect.gen(function* () {
    const accountId = AccountId.make("2c4e6a8b-1d3f-4a5b-8c7d-9e0f1a2b3c4d");
    const upstream = vi.fn<typeof fetch>();
    const generators = yield* TextGenerators.TextGenerators.pipe(
      Effect.provide(
        layer({ label: "Judge key", accountId }).pipe(
          Layer.provide(
            Layer.mock(AccountStore.AccountStore)({
              apiKey: (id) =>
                Effect.fail(
                  new AccountStore.AccountApiKeyUnavailableError({
                    accountId: id,
                    reason: "not_found",
                  }),
                ),
            }),
          ),
        ),
      ),
    );
    const failure = yield* Effect.flip(
      (yield* generators.runner(ID))!(request).pipe(
        Effect.provideService(FetchHttpClient.Fetch, upstream),
      ),
    );
    expect(failure.detail).toBe(
      "Judge key can't run. Its account was removed. Choose another API-key account.",
    );
    expect(upstream).not.toHaveBeenCalled();
  }),
);

it.effect("a turned-off text generator fails instead of calling its API", () =>
  Effect.gen(function* () {
    const upstream = vi.fn<typeof fetch>();
    const generators = yield* TextGenerators.TextGenerators.pipe(
      Effect.provide(layer({ enabled: false, label: "OpenRouter" })),
    );
    const run = yield* generators.runner(ID);
    const failure = yield* Effect.flip(
      run!(request).pipe(Effect.provideService(FetchHttpClient.Fetch, upstream)),
    );
    expect(failure.detail).toBe("OpenRouter is off. Turn it on in Settings → Providers.");
    expect(upstream).not.toHaveBeenCalled();
  }),
);

it.effect("an endpoint account's instance judges against its own endpoint with its key", () =>
  Effect.gen(function* () {
    const endpointAccount = AccountId.make("3d5f7a9b-2e4f-4b6c-9d8e-0f1a2b3c4d5e");
    const codexAccount = AccountId.make("2c4e6a8b-1d3f-4a5b-8c7d-9e0f1a2b3c4d");
    const endpoint = {
      api: "openaiCompatible",
      baseUrl: "https://llm.example.test/v1",
      models: ["qwen-coder"],
    } as const;
    const account = (id: AccountId, kind: AccountRecord["kind"]): AccountRecord => ({
      id,
      kind,
      label: "Work endpoint",
      identity: {},
      state: "ready",
      scope: "fleet",
      enabled: true,
      order: 0,
      weight: 1,
      credentialGeneration: 1,
      ...(kind === "opencode-api-key" ? { endpoint } : {}),
    });
    const upstream = vi.fn<typeof fetch>(async (url, init) => {
      expect(String(url)).toBe("https://llm.example.test/v1/chat/completions");
      expect(new Headers(init?.headers).get("authorization")).toBe("Bearer vault-key");
      expect(JSON.parse(String(init?.body)).model).toBe("qwen-coder");
      return Response.json({ choices: [{ message: { content: '{"effort":"low"}' } }] });
    });
    const generators = yield* TextGenerators.TextGenerators.pipe(
      Effect.provide(
        layer({}).pipe(
          Layer.provide(
            Layer.mock(AccountStore.AccountStore)({
              list: Effect.succeed([
                account(endpointAccount, "opencode-api-key"),
                account(codexAccount, "codex-api-key"),
              ]),
              apiKey: () =>
                Effect.succeed({
                  kind: "opencode-api-key",
                  apiKey: Redacted.make("vault-key"),
                  endpoint,
                }),
            }),
          ),
        ),
      ),
    );
    const instanceId = accountInstanceId(endpointAccount);
    const run = yield* generators.endpointRunner(instanceId);
    expect(run).toBeDefined();
    const { opinion } = yield* TextGenerationOperations.fromRunner("Endpoint", run!)
      .judge({
        system: 'Rate the effort. Return JSON: {"effort": "low" | "high"}.',
        prompt: "Rename one variable.",
        outputSchema: Schema.Struct({ effort: Schema.Literals(["low", "high"]) }),
        modelSelection: { instanceId, model: "qwen-coder" },
        deadline: Duration.seconds(2),
      })
      .pipe(Effect.provideService(FetchHttpClient.Fetch, upstream));
    expect(opinion).toEqual({ effort: "low" });
    expect(upstream).toHaveBeenCalledTimes(1);
    // A vendor key's harness keeps its own judge; a text generator is no account's instance.
    expect(yield* generators.endpointRunner(accountInstanceId(codexAccount))).toBeUndefined();
    expect(yield* generators.endpointRunner(ID)).toBeUndefined();
  }),
);

it.effect("checks unsaved settings, keeping the saved key behind a redaction marker", () =>
  Effect.gen(function* () {
    const seen: Array<{ url: string; auth: string | null }> = [];
    const upstream = vi.fn<typeof fetch>(async (url, init) => {
      seen.push({ url: String(url), auth: new Headers(init?.headers).get("authorization") });
      return String(url).endsWith("/chat/completions")
        ? Response.json({
            model: JSON.parse(String(init?.body)).model,
            choices: [{ finish_reason: "stop", message: { content: "OK" } }],
          })
        : Response.json({ data: [{ id: "model-a" }] });
    });
    const generators = yield* TextGenerators.TextGenerators.pipe(
      Effect.provide(layer({ apiKey: "saved-key" })),
    );
    const list = (id: string, config: Partial<TextGeneratorConfig>) =>
      generators
        .listModels({
          id: ProviderInstanceId.make(id),
          config: {
            kind: "openaiCompatible",
            baseUrl: "https://new.test/v1",
            apiKey: "",
            enabled: true,
            ...config,
          },
        })
        .pipe(Effect.provideService(FetchHttpClient.Fetch, upstream));

    expect((yield* list("draft", { apiKey: "typed-key" })).models).toEqual([
      { id: "model-a", name: "model-a" },
    ]);
    yield* list(ID, { apiKey: SECRET_REDACTED, baseUrl: "https://api.test/v1" });
    // The saved key goes only to the endpoint it was saved for.
    yield* list(ID, { apiKey: SECRET_REDACTED });
    expect(seen).toEqual([
      { url: "https://new.test/v1/models", auth: "Bearer typed-key" },
      { url: "https://api.test/v1/models", auth: "Bearer saved-key" },
      { url: "https://new.test/v1/models", auth: null },
    ]);

    // Listing alone proves nothing about the key on some APIs; a test asks the model itself.
    const tested = yield* generators
      .listModels({ id: ID, test: true, model: "chosen/model" })
      .pipe(Effect.provideService(FetchHttpClient.Fetch, upstream));
    expect(tested.testedModel).toBe("chosen/model");
    expect(seen.at(-1)).toEqual({
      url: "https://api.test/v1/chat/completions",
      auth: "Bearer saved-key",
    });

    // An allow-list names agent drivers only, so no unsaved config may reach an API either.
    const managed = yield* TextGenerators.TextGenerators.pipe(
      Effect.provide(
        layer(
          { apiKey: "saved-key" },
          {
            organization: "Example Corp",
            lockedSettings: [],
            limits: {
              providers: {
                allowedDrivers: [ProviderDriverKind.make("codex")],
                lockedInstanceFields: {},
              },
            },
          },
        ),
      ),
    );
    const requestsBefore = seen.length;
    const refused = yield* managed
      .listModels({
        id: ProviderInstanceId.make("draft"),
        config: {
          kind: "openaiCompatible",
          baseUrl: "https://new.test/v1",
          apiKey: "k",
          enabled: true,
        },
        test: true,
      })
      .pipe(Effect.provideService(FetchHttpClient.Fetch, upstream), Effect.flip);
    expect(refused.detail).toContain("policy");
    expect(seen).toHaveLength(requestsBefore);
  }),
);
