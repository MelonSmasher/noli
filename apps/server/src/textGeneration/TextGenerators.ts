import {
  accountIdOfInstance,
  type AccountVendorApiKeyKind,
  type ListTextGeneratorModelsInput,
  type ListTextGeneratorModelsResult,
  type ProviderInstanceId,
  TextGenerationError,
  type TextGeneratorConfig,
  TextGeneratorError,
  type TextGeneratorModel,
  textGeneratorForSelection,
  type TextGeneratorKind,
} from "@noli/contracts";
import * as TextGenerationOperations from "@noli/provider-core/server/textGenerationOperations";
import * as SecretResolver from "@noli/secret-provider-core/server/SecretResolver";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Redacted from "effect/Redacted";
import * as Ref from "effect/Ref";
import { HttpClient } from "effect/http";

import * as AccountStore from "../accounts/AccountStore.ts";
import * as SecretResolverLayer from "../secrets/SecretResolver.ts";
import { requireSettingsSecret } from "../secrets/settingsSecretValue.ts";
import * as ServerSettings from "../serverSettings.ts";
import { SECRET_REDACTED } from "../settingsSecrets.ts";
import {
  TEXT_GENERATOR_DRIVERS,
  type TextGeneratorConnection,
  TextGeneratorRequestError,
} from "./textGeneratorDrivers.ts";

/** Text generators configured in settings: model APIs that generate text but cannot run agents. */
export class TextGenerators extends Context.Service<
  TextGenerators,
  {
    /** The runner for a text generator id, or undefined when the id names no text generator. */
    readonly runner: (
      id: ProviderInstanceId,
    ) => Effect.Effect<TextGenerationOperations.Runner | undefined>;
    /**
     * A runner against the endpoint an endpoint account's instance (`opencode-api-key`) reaches,
     * with the account's own key, or undefined for any other id. Its judge needs no harness.
     */
    readonly endpointRunner: (
      id: ProviderInstanceId,
    ) => Effect.Effect<TextGenerationOperations.Runner | undefined>;
    readonly listModels: (
      input: ListTextGeneratorModelsInput,
    ) => Effect.Effect<ListTextGeneratorModelsResult, TextGeneratorError>;
  }
>()("noli/textGeneration/TextGenerators") {}

interface CachedModels {
  readonly config: TextGeneratorConfig;
  readonly models: ReadonlyArray<TextGeneratorModel>;
}

/** The generator's name for messages: its label, else the host it reaches. */
const generatorLabel = (config: TextGeneratorConfig) => {
  if (config.label) return config.label;
  try {
    return new URL(config.baseUrl).host;
  } catch {
    return "The model API";
  }
};

/**
 * The API each API-key account's key belongs to. Gemini keys use Google's OpenAI-compatible
 * endpoint, which takes the key as a bearer token, so no Gemini driver is needed.
 */
const ACCOUNT_ENDPOINTS: Record<
  AccountVendorApiKeyKind,
  { readonly kind: TextGeneratorKind; readonly baseUrl: string }
> = {
  "claude-api-key": { kind: "anthropic", baseUrl: "https://api.anthropic.com/v1" },
  "codex-api-key": { kind: "openaiCompatible", baseUrl: "https://api.openai.com/v1" },
  "antigravity-api-key": {
    kind: "openaiCompatible",
    baseUrl: "https://generativelanguage.googleapis.com/v1beta/openai",
  },
};

/** @public */
export const make = Effect.gen(function* () {
  const settingsService = yield* ServerSettings.ServerSettingsService;
  const secrets = yield* SecretResolver.SecretResolver;
  const http = yield* HttpClient.HttpClient;
  // Optional so text generation built without accounts still constructs.
  const accounts = yield* Effect.serviceOption(AccountStore.AccountStore);
  const modelCache = yield* Ref.make(new Map<ProviderInstanceId, CachedModels>());
  // Settings already drop saved generators under an allow-list; this stops unsaved ones too.
  const allowListed =
    settingsService.managedPolicy?.limits?.providers?.allowedDrivers !== undefined;

  const readConfig = Effect.fn("TextGenerators.readConfig")(function* (id: ProviderInstanceId) {
    const settings = yield* settingsService.getSettings.pipe(
      Effect.mapError(
        (cause) =>
          new TextGeneratorRequestError({
            detail: "Couldn't read this environment's settings.",
            cause,
          }),
      ),
    );
    return textGeneratorForSelection(settings, id);
  });

  const connect = Effect.fn("TextGenerators.connect")(function* (config: TextGeneratorConfig) {
    if (config.accountId !== undefined) {
      const accountId = config.accountId;
      const account = yield* Option.match(accounts, {
        onNone: () =>
          Effect.fail(
            new AccountStore.AccountApiKeyUnavailableError({ accountId, reason: "not_found" }),
          ),
        onSome: (store) => store.apiKey(accountId),
      }).pipe(
        Effect.mapError(
          (cause) =>
            new TextGeneratorRequestError({
              detail: `${generatorLabel(config)} can't run. ${cause.message}`,
              cause,
            }),
        ),
      );
      // An endpoint account reaches its own endpoint, with the API it named.
      const resolved = {
        ...config,
        ...(account.kind === "opencode-api-key"
          ? { kind: account.endpoint.api, baseUrl: account.endpoint.baseUrl }
          : ACCOUNT_ENDPOINTS[account.kind]),
      };
      return {
        driver: TEXT_GENERATOR_DRIVERS[resolved.kind],
        connection: {
          baseUrl: resolved.baseUrl,
          apiKey: Redacted.value(account.apiKey),
          label: generatorLabel(resolved),
        } satisfies TextGeneratorConnection,
      };
    }
    const apiKey = yield* requireSettingsSecret(secrets, config.apiKey).pipe(
      Effect.mapError((cause) => new TextGeneratorRequestError({ detail: cause.message, cause })),
    );
    return {
      driver: TEXT_GENERATOR_DRIVERS[config.kind],
      connection: {
        baseUrl: config.baseUrl,
        apiKey,
        label: generatorLabel(config),
      } satisfies TextGeneratorConnection,
    };
  });

  const runnerFor =
    (config: TextGeneratorConfig): TextGenerationOperations.Runner =>
    (request) =>
      connect(config).pipe(
        Effect.flatMap(({ driver, connection }) =>
          driver
            .generate(connection, request.modelSelection.model, request.prompt)
            .pipe(Effect.map((text) => ({ text, label: connection.label }))),
        ),
        Effect.provideService(HttpClient.HttpClient, http),
        Effect.mapError(
          (error) =>
            new TextGenerationError({
              operation: request.operation,
              detail: error.detail,
              cause: error,
            }),
        ),
        Effect.flatMap(({ text, label }) =>
          TextGenerationOperations.decodeJsonReply(request, label, text),
        ),
      );

  const runner = Effect.fn("TextGenerators.runner")(function* (id: ProviderInstanceId) {
    const config = yield* readConfig(id).pipe(Effect.orElseSucceed(() => undefined));
    if (config === undefined) return undefined;
    const label = generatorLabel(config);
    if (!config.enabled) {
      return ((request) =>
        Effect.fail(
          new TextGenerationError({
            operation: request.operation,
            detail: `${label} is off. Turn it on in Settings → Providers.`,
          }),
        )) satisfies TextGenerationOperations.Runner;
    }
    return TextGenerationOperations.withoutInvestigation(label, runnerFor(config));
  });

  const endpointRunner = Effect.fn("TextGenerators.endpointRunner")(function* (
    id: ProviderInstanceId,
  ) {
    const accountId = accountIdOfInstance(id);
    if (accountId === undefined || Option.isNone(accounts)) return undefined;
    const account = (yield* accounts.value.list).find((candidate) => candidate.id === accountId);
    if (account?.kind !== "opencode-api-key" || account.endpoint === undefined) return undefined;
    return TextGenerationOperations.withoutInvestigation(
      account.label,
      runnerFor({
        kind: account.endpoint.api,
        label: account.label,
        baseUrl: account.endpoint.baseUrl,
        apiKey: "",
        accountId,
        enabled: true,
      }),
    );
  });

  const listModels = Effect.fn("TextGenerators.listModels")(
    function* (input: ListTextGeneratorModelsInput) {
      if (allowListed) {
        return yield* new TextGeneratorRequestError({
          detail: "Your organization's provider policy turns off text generators.",
        });
      }
      const saved = yield* readConfig(input.id);
      const config =
        input.config === undefined
          ? saved
          : input.config.apiKey === SECRET_REDACTED
            ? // The saved key goes only to the endpoint it was saved for.
              {
                ...input.config,
                apiKey: saved?.baseUrl === input.config.baseUrl ? saved.apiKey : "",
              }
            : input.config;
      if (config === undefined) {
        return yield* new TextGeneratorRequestError({
          detail: "That text generator no longer exists.",
        });
      }
      // Checking unsaved settings, or testing, must reach the API rather than trust the cache.
      const fresh = input.config !== undefined || input.test === true;
      const cached = (yield* Ref.get(modelCache)).get(input.id);
      // Keyed on the whole config so a changed URL or key never serves another API's list.
      if (
        !fresh &&
        input.refresh !== true &&
        cached !== undefined &&
        Equal.equals(cached.config, config)
      ) {
        return { models: cached.models };
      }
      const { driver, connection } = yield* connect(config);
      const models = yield* driver.listModels(connection).pipe(
        Effect.map((listed) => listed.map(({ id, name }) => ({ id, name }))),
        Effect.provideService(HttpClient.HttpClient, http),
      );
      if (input.test === true) {
        // An explicit test sends one tiny request: some APIs list models without checking the key.
        const model =
          input.model ??
          (models.find((candidate) => /haiku|mini|flash|nano/i.test(candidate.id)) ?? models[0])
            ?.id;
        if (model === undefined) {
          return yield* new TextGeneratorRequestError({
            detail: `${connection.label} lists no models to test with.`,
          });
        }
        yield* driver
          .generate(connection, model, "Reply with OK.")
          .pipe(Effect.provideService(HttpClient.HttpClient, http));
        return { models, testedModel: model };
      }
      yield* Ref.update(modelCache, (current) =>
        new Map(current).set(input.id, { config, models }),
      );
      return { models };
    },
    Effect.mapError((error) => new TextGeneratorError({ detail: error.detail })),
  );

  return TextGenerators.of({ runner, endpointRunner, listModels });
});

export const layer = Layer.effect(TextGenerators, make).pipe(
  Layer.provide(SecretResolverLayer.layer),
);
