import { scopeThreadRef } from "@noli/client-runtime/environment";
import {
  type AtomCommand,
  runAtomCommand,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import type {
  EnvironmentId,
  ResponseContextRecord,
  ThreadContextRecord,
  ThreadId,
} from "@noli/contracts";
import { collectComposerContextReferences } from "@noli/shared/composerContextReferences";
import { msg } from "gt-react";

import { stackedThreadToast, toastManager } from "~/components/ui/toast";
import { m } from "~/i18n/messages";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import { readThreadShell } from "~/state/entities";
import { environmentPresentations } from "~/state/presentation";
import { servesThreadReferences, threadReferenceCommands } from "./atoms";
import {
  prepareThreadReferences,
  type ThreadReferenceCalls,
  type ThreadReferenceFailure,
  type ThreadReferenceSource,
  threadReferenceSources,
  withThreadReferences,
} from "./prepareThreadReferences";

function readPresentation(environmentId: EnvironmentId) {
  return appAtomRegistry.get(environmentPresentations.presentationsAtom).get(environmentId);
}

function readReferencesThreads(environmentId: EnvironmentId): boolean {
  return servesThreadReferences(readPresentation(environmentId));
}

function machineLabel(environmentId: EnvironmentId) {
  return readPresentation(environmentId)?.entry.target.label ?? m(msg("the other machine"));
}

function failureText(reason: ThreadReferenceFailure) {
  switch (reason) {
    case "denied":
      return m(msg("That machine refused access to this thread."));
    case "unavailable":
      return m(msg("The machine or its Mesh connection did not answer."));
    case "capability":
      return m(msg("Update Noli on both machines and turn on Noli Mesh."));
    case "limit":
      return m(msg("Too many live references are in progress. Try again shortly."));
    case "cancelled":
      return m(msg("The conversation changed before access was granted."));
  }
}

async function call<W, A, E>(command: AtomCommand<W, A, E>, input: W): Promise<A> {
  const result = await runAtomCommand(appAtomRegistry, command, input, {
    reportFailure: false,
  });
  if (result._tag === "Success") return result.value;
  throw squashAtomCommandFailure(result);
}

const calls: ThreadReferenceCalls = {
  prepare: (environmentId, input) =>
    call(threadReferenceCommands.prepare, { environmentId, input }),
  delegate: (environmentId, input) =>
    call(threadReferenceCommands.delegate, { environmentId, input }),
  activate: (environmentId, input) =>
    call(threadReferenceCommands.activate, { environmentId, input }),
  revoke: (environmentId, input) => call(threadReferenceCommands.revoke, { environmentId, input }),
};

interface MessageReferenceRecords {
  readonly threadContexts: ReadonlyArray<ThreadContextRecord>;
  readonly replyTo: ResponseContextRecord | null;
}

export interface ComposerThreadReferences {
  /**
   * Issues the live grants the message needs and returns its records carrying them. Rejects,
   * after a toast naming the thread and the reason, when any grant fails.
   */
  readonly grant: (records: MessageReferenceRecords) => Promise<{
    threadContexts: ThreadContextRecord[];
    replyTo: ResponseContextRecord | null;
  }>;
}

/**
 * Checks, without a network call, that every thread on another machine the message refers to
 * can be referenced live from this thread. Returns null after a toast when one cannot.
 */
export function checkThreadReferences(input: {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  /** A draft's thread is created by its first message, so it has no shell until then. */
  readonly draft: boolean;
  readonly text: string;
  readonly threadContexts: ReadonlyArray<ThreadContextRecord>;
  readonly replyTo: ResponseContextRecord | null;
  readonly linkedEnvironments: ReadonlyMap<EnvironmentId, string>;
  /** Grants bind to one destination thread; a send that starts several threads has none yet. */
  readonly singleThread: boolean;
}): ComposerThreadReferences | null {
  const { environmentId, threadId } = input;
  const found = threadReferenceSources({
    environmentId,
    linkedEnvironments: input.linkedEnvironments,
    threadContexts: input.threadContexts,
    referencedContextIds: new Set(
      collectComposerContextReferences(input.text).map((occurrence) => occurrence.contextId),
    ),
    replyTo: input.replyTo,
  });
  const destinationReferences = readReferencesThreads(environmentId);
  const blocked = found.threads.find(
    (source) => !destinationReferences || !readReferencesThreads(source.environmentId),
  );
  if (blocked !== undefined) {
    const machine = machineLabel(destinationReferences ? blocked.environmentId : environmentId);
    toastManager.add(
      stackedThreadToast({
        type: "warning",
        title: m(msg`Update ${{ machine }} to reference its threads`),
      }),
    );
    return null;
  }
  const first = found.threads[0];
  if (first !== undefined && !input.singleThread) {
    toastManager.add(
      stackedThreadToast({
        type: "warning",
        title: m(
          msg`Couldn't authorize ${{ title: first.title }} on ${{ machine: machineLabel(first.environmentId) }}`,
        ),
        description: m(msg("Send it to one model to reference threads on other machines.")),
      }),
    );
    return null;
  }
  // A quote is readable as text without a grant, so a machine that cannot issue one keeps it.
  const sources: ThreadReferenceSource[] = [
    ...found.threads,
    ...(input.singleThread && destinationReferences
      ? found.responses.filter((source) => readReferencesThreads(source.environmentId))
      : []),
  ];
  const destination = scopeThreadRef(environmentId, threadId);
  return {
    grant: async (records) => {
      const outcome = await prepareThreadReferences({
        destination: { environmentId, threadId },
        sources,
        calls,
        isCurrent: () => {
          const shell = readThreadShell(destination);
          return shell === null ? input.draft : shell.archivedAt === null;
        },
      });
      if (outcome.ok) return withThreadReferences(records, outcome.grants);
      const title = m(
        msg`Couldn't authorize ${{ title: outcome.source.title }} on ${{ machine: machineLabel(outcome.source.environmentId) }}`,
      );
      toastManager.add(
        stackedThreadToast({
          type: "warning",
          title,
          description: failureText(outcome.reason),
        }),
      );
      throw new Error(title);
    },
  };
}
