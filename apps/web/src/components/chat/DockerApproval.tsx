import { useAtomValue } from "@effect/atom-react";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import type {
  DockerApprovalAnswer,
  DockerApprovalDetail,
  RuntimeRequestId,
  ScopedThreadRef,
} from "@noli/contracts";
import { msg, T, useGT, useMessages, Var } from "gt-react";
import { useState } from "react";
import { dockerEnvironment } from "../../state/docker";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { ApprovalText } from "./ApprovalText";

const ANSWER_ORDER = ["decline", "allowProject", "allowOnce", "allowThread"] as const;

const ANSWER_LABELS = {
  decline: msg({ context: "verb, response to an approval request" })`Decline`,
  allowOnce: msg("Allow once"),
  allowProject: msg("Always for this project"),
  allowThread: msg("Allow for this thread"),
  allowProjectCodex: msg("Always for Docker in this project"),
} as const;

/** What a Docker approval asks: the server's sentence, or Codex's command in Noli's words. */
export function DockerApprovalQuestion({
  detail,
  prompt,
}: {
  detail: DockerApprovalDetail;
  prompt: string | undefined;
}) {
  const gt = useGT();
  if (detail.source === "codex") {
    return (
      <p className="min-w-0 font-sans text-foreground select-text! wrap-anywhere">
        <T>
          Codex's sandbox blocks Docker. Run{" "}
          <Var>
            <code className="font-mono">{detail.operation}</code>
          </Var>{" "}
          outside it? Noli checks what it sends through this thread's Docker socket, but outside the
          sandbox it can also write files outside the workspace (
          <code className="font-mono">docker cp</code>, <code className="font-mono">build -o</code>
          ).
        </T>
      </p>
    );
  }
  return (
    <ApprovalText
      text={prompt || detail.operation}
      label={gt`Docker request`}
      className="font-sans text-muted-foreground"
    />
  );
}

/**
 * The answers a Docker approval takes that this client's scopes allow, sent through
 * `docker.answerApproval`: the server holds the request, so no provider answers it.
 */
export function DockerApprovalActions({
  thread,
  requestId,
  detail,
  className,
}: {
  thread: ScopedThreadRef;
  requestId: RuntimeRequestId;
  detail: DockerApprovalDetail;
  className?: string;
}) {
  const gt = useGT();
  const m = useMessages();
  const answer = useAtomCommand(dockerEnvironment.answerApproval, {
    label: "answer Docker approval",
    reportFailure: false,
  });
  const [responding, setResponding] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = (choice: DockerApprovalAnswer) => ({
    threadId: thread.threadId,
    requestId,
    answer: choice,
  });
  const permission = dockerEnvironment.answerApproval.permissionAtom;
  const permitted = {
    decline: useAtomValue(permission(thread.environmentId, input("decline"))),
    allowOnce: useAtomValue(permission(thread.environmentId, input("allowOnce"))),
    allowProject: useAtomValue(permission(thread.environmentId, input("allowProject"))),
    allowThread: useAtomValue(permission(thread.environmentId, input("allowThread"))),
  };
  const answers = ANSWER_ORDER.filter(
    (choice) => detail.answers.includes(choice) && permitted[choice],
  );

  const send = async (choice: DockerApprovalAnswer) => {
    if (responding) return;
    setResponding(true);
    setError(null);
    const result = await answer({ environmentId: thread.environmentId, input: input(choice) });
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      const failure = squashAtomCommandFailure(result);
      setError(
        failure instanceof Error ? failure.message : gt`Failed to submit approval decision.`,
      );
    }
    setResponding(false);
  };

  if (answers.length === 0) {
    return (
      <p className="text-muted-foreground">
        <T>Answering Docker requests needs terminal access to this machine.</T>
      </p>
    );
  }
  return (
    <>
      <div className={className}>
        {answers.map((choice) => (
          <Button
            key={choice}
            size="sm-multiline"
            variant={choice === "allowOnce" || choice === "allowThread" ? "default" : "outline"}
            disabled={responding}
            onClick={() => void send(choice)}
          >
            {m(
              choice === "allowProject" && detail.source === "codex"
                ? ANSWER_LABELS.allowProjectCodex
                : ANSWER_LABELS[choice],
            )}
          </Button>
        ))}
      </div>
      {error !== null ? (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      ) : null}
    </>
  );
}
