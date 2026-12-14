import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import type { ModelSelection, ProjectId, ProviderInstanceId } from "@noli/contracts";
import {
  anyAccountDriverOf,
  isProviderAvailable,
  isProviderTextGenerationCapable,
  resolveProjectProviderInstanceEnabled,
} from "@noli/contracts";
import * as DateTime from "effect/DateTime";
import { exhaustedUsageWindow } from "@noli/shared/usageLimits";
import { fallbackTextGenerationModelSelection } from "@noli/shared/serverSettings";
import * as ServerSettings from "../serverSettings.ts";
import type {
  JudgeInput,
  JudgingTextGeneration,
  ProviderTextGeneration,
} from "@noli/provider-core/server/textGeneration";
import { TextGenerationError } from "@noli/contracts";

import * as ProviderInstallationGate from "../provider/ProviderInstallationGate.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import type { ProviderInstance } from "@noli/provider-core/server/driver";
import * as SourceControlProviderRegistry from "../sourceControl/SourceControlProviderRegistry.ts";
import * as ThreadTitleLinks from "./ThreadTitleLinks.ts";
import * as TextGenerators from "./TextGenerators.ts";
import * as AccountResolver from "../routing/AccountResolver.ts";
import { withAnyAccountProviders } from "../routing/anyAccountProviders.ts";
import { withModelDefaultEffort } from "../routing/effortDefaults.ts";
import * as TextGenerationOperations from "@noli/provider-core/server/textGenerationOperations";

export type {
  BranchNameGenerationInput,
  BranchNameGenerationResult,
  CommitMessageGenerationInput,
  CommitMessageGenerationResult,
  PrContentGenerationInput,
  PrContentGenerationResult,
  ReviewGuideGenerationInput,
  ReviewGuideGenerationResult,
  ThreadTitleGenerationInput,
  ThreadTitleGenerationResult,
  TranscriptionPostProcessingInput,
  TranscriptionPostProcessingResult,
} from "@noli/provider-core/server/textGeneration";

export class TextGeneration extends Context.Service<TextGeneration, JudgingTextGeneration>()(
  "noli/textGeneration/TextGeneration",
) {}

type TextGenerationOp =
  | "generateCommitMessage"
  | "generatePrContent"
  | "generateBranchName"
  | "generateThreadTitle"
  | "generateReviewGuide"
  | "generateTranscriptionPostProcessing"
  | "judge";

const resolveInstance = (
  registry: ProviderInstanceRegistry.ProviderInstanceRegistry["Service"],
  operation: TextGenerationOp,
  instanceId: ProviderInstanceId,
): Effect.Effect<ProviderInstance["textGeneration"], TextGenerationError> =>
  registry.getInstance(instanceId).pipe(
    Effect.flatMap((instance) =>
      instance
        ? Effect.succeed(instance.textGeneration)
        : Effect.fail(
            new TextGenerationError({
              operation,
              detail: `No provider instance registered for id '${instanceId}'.`,
            }),
          ),
    ),
  );

/** @public */
export const make = Effect.gen(function* () {
  const registry = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const sourceControl = yield* SourceControlProviderRegistry.SourceControlProviderRegistry;
  const serverSettings = yield* ServerSettings.ServerSettingsService;
  const installationGate = yield* ProviderInstallationGate.ProviderInstallationGate;
  const textGenerators = yield* TextGenerators.TextGenerators;
  const accountResolver = yield* AccountResolver.AccountResolver;
  const generate = Effect.fn("TextGeneration.generate")(function* <A>(
    operation: TextGenerationOp,
    selection: ModelSelection,
    projectId: ProjectId | null | undefined,
    invoke: (
      service: ProviderTextGeneration,
      modelSelection: ModelSelection,
    ) => Effect.Effect<A, TextGenerationError>,
  ) {
    // An endpoint account judges against its own endpoint: its harness keeps no warm session.
    const textGenerator =
      (yield* textGenerators.runner(selection.instanceId)) ??
      (operation === "judge"
        ? yield* textGenerators.endpointRunner(selection.instanceId)
        : undefined);
    if (textGenerator !== undefined && operation !== "generateReviewGuide") {
      return yield* invoke(
        TextGenerationOperations.fromRunner("TextGenerator", textGenerator),
        selection,
      );
    }
    // "Any account" runs on one of the harness's accounts, as a turn does; its checks are that account's.
    const requested = selection;
    selection = yield* accountResolver.resolve({ selection, projectId: projectId ?? null }).pipe(
      Effect.map((resolution) => resolution.selection),
      Effect.orElseSucceed(() => selection),
    );
    const rejectedId = selection.instanceId;
    const instances = yield* registry.listInstances;
    const snapshots = withAnyAccountProviders(
      yield* Effect.forEach(instances, (instance) => instance.snapshot.getSnapshot),
    );
    // An "any account" instance investigates when its harness's accounts do.
    const investigates = (instanceId: string) => {
      const anyAccountDriver = anyAccountDriverOf(instanceId);
      return instances.some(
        (instance) =>
          (anyAccountDriver === undefined
            ? instance.instanceId === instanceId
            : instance.driverKind === anyAccountDriver) && instance.investigatesCheckout === true,
      );
    };
    const now = DateTime.toEpochMillis(yield* DateTime.now);
    const selected = snapshots.find((provider) => provider.instanceId === selection.instanceId);
    const selectedDisabled = selected?.enabled === false;
    // A review guide reaches a text generator or non-investigating agent only through a fallback.
    const cannotInvestigate =
      operation === "generateReviewGuide" &&
      (textGenerator !== undefined ||
        (selected !== undefined && !investigates(selected.instanceId)));
    // Only a failed probe counts: a pending one is also not installed yet.
    const unusable =
      cannotInvestigate ||
      selectedDisabled ||
      // A harness with no account has no "any account" instance to run on.
      (selected === undefined && anyAccountDriverOf(selection.instanceId) !== undefined) ||
      (selected?.enabled === true &&
        (!isProviderTextGenerationCapable(selected) ||
          selected.models.find((model) => model.slug === selection.model)
            ?.supportsTextGeneration === false ||
          (selected.status === "error" &&
            (!selected.installed || selected.auth.status === "unauthenticated"))));
    if (unusable || exhaustedUsageWindow(selected, now, selection.model)) {
      const settings = yield* serverSettings.getSettings.pipe(
        Effect.mapError(
          (cause) =>
            new TextGenerationError({
              operation,
              detail: "Could not read fallback model settings.",
              cause,
            }),
        ),
      );
      const rejected = selection;
      const fallbackWhere = (sameInstance: boolean) =>
        fallbackTextGenerationModelSelection(
          settings.providerInstances,
          (instanceId, _driver, model) => {
            const provider = snapshots.find((candidate) => candidate.instanceId === instanceId);
            return (
              (sameInstance
                ? model !== rejected.model
                : instanceId !== rejected.instanceId && instanceId !== requested.instanceId) &&
              provider?.enabled === true &&
              resolveProjectProviderInstanceEnabled(settings, projectId ?? null, instanceId) &&
              provider.installed &&
              provider.auth.status !== "unauthenticated" &&
              provider.status !== "error" &&
              isProviderAvailable(provider) &&
              isProviderTextGenerationCapable(provider) &&
              provider.models.find((candidate) => candidate.slug === model)
                ?.supportsTextGeneration !== false &&
              (operation !== "generateReviewGuide" || investigates(instanceId)) &&
              !exhaustedUsageWindow(provider, now, model)
            );
          },
          { defaultModelSelection: settings.defaultModelSelection },
        );
      // Another instance first; the rejected instance's other models only when none qualifies.
      selection = fallbackWhere(false) ?? fallbackWhere(true) ?? selection;
    }
    if (cannotInvestigate && selection.instanceId === rejectedId) {
      return yield* new TextGenerationError({
        operation,
        detail:
          "Review guides need a coding agent that can read the checkout. None is ready. Pick Codex or Claude as the review guide model in Settings → Source control & issues.",
      });
    }
    if (selectedDisabled && selection.instanceId === selected.instanceId) {
      return yield* new TextGenerationError({
        operation,
        detail:
          "No text generation provider is available. Enable a provider that can generate text in Settings → Providers.",
      });
    }
    const target = yield* accountResolver.resolve({ selection, projectId: projectId ?? null }).pipe(
      Effect.map((resolution) => resolution.selection),
      Effect.mapError(
        (cause) => new TextGenerationError({ operation, detail: cause.message, cause }),
      ),
    );
    return yield* installationGate.execute(
      target.instanceId,
      resolveInstance(registry, operation, target.instanceId).pipe(
        Effect.flatMap((service) => invoke(service, withModelDefaultEffort(target, snapshots))),
      ),
    );
  });
  return TextGeneration.of({
    generateCommitMessage: Effect.fn("TextGeneration.generateCommitMessage")(function (input) {
      return generate(
        "generateCommitMessage",
        input.modelSelection,
        input.projectId,
        (service, modelSelection) => service.generateCommitMessage({ ...input, modelSelection }),
      );
    }),
    generatePrContent: Effect.fn("TextGeneration.generatePrContent")(function (input) {
      return generate(
        "generatePrContent",
        input.modelSelection,
        input.projectId,
        (service, modelSelection) => service.generatePrContent({ ...input, modelSelection }),
      );
    }),
    generateBranchName: Effect.fn("TextGeneration.generateBranchName")(function (input) {
      return generate(
        "generateBranchName",
        input.modelSelection,
        input.projectId,
        (service, modelSelection) => service.generateBranchName({ ...input, modelSelection }),
      );
    }),
    generateReviewGuide: Effect.fn("TextGeneration.generateReviewGuide")(function (input) {
      return generate(
        "generateReviewGuide",
        input.modelSelection,
        input.projectId,
        (service, modelSelection) => service.generateReviewGuide({ ...input, modelSelection }),
      );
    }),
    generateTranscriptionPostProcessing: Effect.fn(
      "TextGeneration.generateTranscriptionPostProcessing",
    )(function (input) {
      return generate(
        "generateTranscriptionPostProcessing",
        input.modelSelection,
        null,
        (service, modelSelection) =>
          service.generateTranscriptionPostProcessing({ ...input, modelSelection }),
      );
    }),
    judge: Effect.fn("TextGeneration.judge")(function <A, I>(input: JudgeInput<A, I>) {
      // A source that cannot judge fails the call, which the judge counts as no opinion.
      return generate("judge", input.modelSelection, input.projectId, (service, modelSelection) =>
        service.judge === undefined
          ? Effect.fail(
              new TextGenerationError({
                operation: "judge",
                detail: "This provider cannot judge.",
              }),
            )
          : service.judge({ ...input, modelSelection }),
      );
    }),
    generateThreadTitle: Effect.fn("TextGeneration.generateThreadTitle")(function (input) {
      return generate(
        "generateThreadTitle",
        input.modelSelection,
        input.projectId,
        (textGeneration, modelSelection) =>
          Effect.gen(function* () {
            const linkedContext =
              input.linkedContext ??
              (yield* ThreadTitleLinks.resolveThreadTitleLinks(input).pipe(
                Effect.provideService(
                  SourceControlProviderRegistry.SourceControlProviderRegistry,
                  sourceControl,
                ),
              ));
            return yield* textGeneration.generateThreadTitle({
              ...input,
              linkedContext,
              modelSelection,
            });
          }),
      );
    }),
  });
});

export const layer = Layer.effect(TextGeneration, make).pipe(
  Layer.provideMerge(TextGenerators.layer),
);
