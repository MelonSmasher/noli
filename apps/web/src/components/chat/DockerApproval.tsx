import { useAtomValue } from "@effect/atom-react";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import {
  approvalTextParts,
  type ApprovalTextLimit,
} from "@noli/client-runtime/state/thread-requests";
import {
  AuthAccessWriteScope,
  type DockerApprovalAnswer,
  type DockerApprovalAsk,
  type DockerApprovalDetail,
  type DockerPolicyRule,
  type RuntimeRequestId,
  type ScopedThreadRef,
} from "@noli/contracts";
import { msg, T, useGT, useMessages, Var } from "gt-react";
import { useState, type ReactNode } from "react";
import { dockerEnvironment } from "../../state/docker";
import { useProject, useQuietThreadShell } from "../../state/entities";
import { useEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
import { useOpenDockerSettings } from "../docker/dockerNavigation";
import { Button, InlineButton } from "../ui/button";
import { ApprovalText } from "./ApprovalText";

type Gt = ReturnType<typeof useGT>;

const ANSWER_ORDER = ["decline", "allowProject", "allowOnce", "allowThread"] as const;

const ANSWER_LABELS = {
  decline: msg({ context: "verb, response to an approval request" })`Decline`,
  allowOnce: msg("Allow once"),
  allowProject: msg("Always for this project"),
  allowThread: msg("Allow for this thread"),
  allowProjectCodex: msg("Always for Docker in this project"),
} as const;

// A fact is one line of a card: shorter than a command's box, with hidden characters still named.
const FACT_LIMIT: ApprovalTextLimit = {
  length: 600,
  namedRuns: 60,
  tailLength: 120,
  tailNamedRuns: 12,
};

/** Text the agent chose, as it will run: characters a screen would not draw are shown by name. */
function Exact({
  text,
  className,
}: {
  readonly text: string;
  readonly className?: string | undefined;
}) {
  const { parts, tail, hiddenLength } = approvalTextParts(text, FACT_LIMIT);
  const draw = (list: typeof parts) =>
    list.map((part, index) =>
      part.named ? (
        // oxlint-disable-next-line react/no-array-index-key -- parts never reorder and two may read alike
        <span key={index} className="rounded-xs bg-warning-surface text-warning-foreground">
          {part.text}
        </span>
      ) : (
        part.text
      ),
    );
  return (
    <span className={className}>
      {draw(parts)}
      {hiddenLength > 0 ? <span className="text-muted-foreground">…</span> : null}
      {draw(tail)}
    </span>
  );
}

/** The project a thread's approval allows things in, for its lasting answer and its reason. */
function useApprovalProjectTitle(thread: ScopedThreadRef | null): string | null {
  const shell = useQuietThreadShell(thread);
  const project = useProject(
    shell === null ? null : { environmentId: shell.environmentId, projectId: shell.projectId },
  );
  return project?.title ?? null;
}

const isAccess = (detail: DockerApprovalDetail) => detail.rule === "access";

type PolicyAsk = DockerApprovalAsk & { readonly rule: DockerPolicyRule };
const isPolicyAsk = (ask: DockerApprovalAsk): ask is PolicyAsk => ask.rule !== "stack";
const isStackAsk = (ask: DockerApprovalAsk) => ask.rule === "stack";

function factLabel(rule: DockerPolicyRule, gt: Gt): string {
  switch (rule) {
    case "bindMounts":
      return gt({ context: "Docker approval fact: a host folder" })`folder`;
    case "privileged":
      return gt({ context: "Docker approval fact" })`privileged`;
    case "capabilities":
      return gt({ context: "Docker approval fact: Linux capabilities" })`capabilities`;
    case "securityOptions":
      return gt({ context: "Docker approval fact: seccomp, AppArmor" })`security`;
    case "devices":
      return gt({ context: "Docker approval fact: host devices" })`devices`;
    case "gpus":
      return gt({ context: "Docker approval fact" })`GPUs`;
    case "sysctls":
      return gt({ context: "Docker approval fact: kernel parameters" })`sysctls`;
    case "hostNamespaces":
      return gt({ context: "Docker approval fact: Linux namespaces" })`namespaces`;
    case "volumeDrivers":
      return gt({ context: "Docker approval fact" })`volume driver`;
    case "publishedPorts":
      return gt({ context: "Docker approval fact: network addresses" })`ports on`;
  }
}

/** Why the rule asked, in the words Settings › Docker › Agent access uses for it. */
function whyAsked(rule: DockerPolicyRule, project: string | null, gt: Gt): string {
  switch (rule) {
    case "bindMounts":
      return project === null
        ? gt`It is outside the project and its worktrees, and folders outside the project are set to Ask.`
        : gt`It is outside ${{ project }} and its worktrees, and folders outside the project are set to Ask.`;
    case "privileged":
      return gt`Privileged containers are set to Ask.`;
    case "capabilities":
      return gt`Added capabilities are set to Ask.`;
    case "securityOptions":
      return gt`Unconfined security options are set to Ask.`;
    case "devices":
      return gt`Host devices are set to Ask.`;
    case "gpus":
      return gt`GPUs are set to Ask.`;
    case "sysctls":
      return gt`Kernel parameters are set to Ask.`;
    case "hostNamespaces":
      return gt`Host namespaces are set to Ask.`;
    case "volumeDrivers":
      return gt`Volume drivers and options are set to Ask.`;
    case "publishedPorts":
      return gt`Ports open to the network are set to Ask.`;
  }
}

/** What Always allows, named: "Always allow this folder in catalog". */
function lastingLabel(asks: ReadonlyArray<PolicyAsk>, project: string, gt: Gt): string {
  const rules = [...new Set(asks.map((ask) => ask.rule))];
  const [rule] = rules;
  if (rules.length !== 1 || rule === undefined) return gt`Always allow these in ${{ project }}`;
  switch (rule) {
    case "bindMounts":
      return asks.length === 1
        ? gt`Always allow this folder in ${{ project }}`
        : gt`Always allow these folders in ${{ project }}`;
    case "privileged":
      return gt`Always allow privileged containers in ${{ project }}`;
    case "capabilities":
      return gt`Always allow added capabilities in ${{ project }}`;
    case "securityOptions":
      return gt`Always allow unconfined security options in ${{ project }}`;
    case "devices":
      return gt`Always allow host devices in ${{ project }}`;
    case "gpus":
      return gt`Always allow GPUs in ${{ project }}`;
    case "sysctls":
      return gt`Always allow kernel parameters in ${{ project }}`;
    case "hostNamespaces":
      return gt`Always allow host namespaces in ${{ project }}`;
    case "volumeDrivers":
      return gt`Always allow volume drivers in ${{ project }}`;
    case "publishedPorts":
      return gt`Always allow open ports in ${{ project }}`;
  }
}

function Headline({ children }: { readonly children: ReactNode }) {
  return (
    <p className="min-w-0 font-sans text-base leading-snug font-semibold text-foreground select-text! wrap-anywhere">
      {children}
    </p>
  );
}

function Facts({ children }: { readonly children: ReactNode }) {
  return (
    <dl className="grid min-w-0 grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1.5 font-sans text-sm">
      {children}
    </dl>
  );
}

function Fact({ label, children }: { readonly label: string; readonly children: ReactNode }) {
  return (
    <>
      <dt className="font-chrome text-xs leading-5 text-muted-foreground">{label}</dt>
      <dd className="min-w-0 leading-5 text-foreground select-text! wrap-anywhere">{children}</dd>
    </>
  );
}

/** Only for a thread on a known machine whose Docker rules this viewer may change. */
function ChangeRule({ thread }: { readonly thread: ScopedThreadRef | null }) {
  const openDockerSettings = useOpenDockerSettings();
  const shell = useQuietThreadShell(thread);
  const canWrite = useEnvironmentScope(shell?.environmentId ?? null, AuthAccessWriteScope);
  if (shell === null || !canWrite) return null;
  return (
    <InlineButton
      onClick={() =>
        openDockerSettings({
          tab: "access",
          environmentId: shell.environmentId,
          projectId: shell.projectId,
        })
      }
    >
      <T>Change the rule</T>
    </InlineButton>
  );
}

/**
 * What a Docker approval asks: a question, then its facts. A server that sends no `asks` gets
 * today's sentence in its box.
 */
export function DockerApprovalQuestion({
  detail,
  prompt,
  thread,
}: {
  detail: DockerApprovalDetail;
  prompt: string | undefined;
  thread: ScopedThreadRef | null;
}) {
  const gt = useGT();
  const project = useApprovalProjectTitle(thread);
  if (detail.source === "codex") {
    return (
      <div className="flex min-w-0 flex-col gap-2.5">
        <Headline>
          <T>Run this Docker command outside Codex's sandbox?</T>
        </Headline>
        <Facts>
          <Fact label={gt({ context: "Docker approval fact: a shell command" })`command`}>
            <code className="font-chrome text-xs">
              <Exact text={detail.operation} />
            </code>
          </Fact>
          <Fact label={gt({ context: "Docker approval fact" })`why asked`}>
            <T>
              Codex's sandbox blocks Docker. Noli checks what it sends through this thread's Docker
              socket, but outside the sandbox it can also write files outside the workspace (
              <code className="font-chrome text-xs">docker cp</code>,{" "}
              <code className="font-chrome text-xs">build -o</code>).
            </T>{" "}
            <ChangeRule thread={thread} />
          </Fact>
        </Facts>
      </div>
    );
  }
  if (isAccess(detail) && detail.asks !== undefined) {
    const stacks = detail.asks.filter(isStackAsk);
    return (
      <div className="flex min-w-0 flex-col gap-2.5">
        <Headline>
          <T>
            Give this thread access to your{" "}
            <Var>
              <Exact text={detail.resource} />
            </Var>
            ?
          </T>
        </Headline>
        <Facts>
          <Fact label={gt({ context: "Docker approval fact: what the agent asks to do" })`request`}>
            <Exact text={detail.operation} />
          </Fact>
          {stacks.map((stack) => (
            <Fact
              key={stack.value}
              label={gt({ context: "Docker approval fact: a compose stack shared too" })`stack`}
            >
              <Exact text={stack.value} className="font-chrome text-xs" />
              {stack.members !== undefined && stack.members.length > 0 ? (
                <span className="block text-muted-foreground">
                  <Exact text={stack.members.join(", ")} />
                </span>
              ) : null}
            </Fact>
          ))}
          {detail.breaks.length > 0 ? (
            <Fact label={gt({ context: "Docker approval fact: what the Docker rules say" })`rules`}>
              <Exact text={detail.breaks.join("; ")} />
            </Fact>
          ) : null}
          <Fact label={gt({ context: "Docker approval fact: what a yes leads to" })`after yes`}>
            <T>This thread may act on it until you revoke it in the thread's Docker panel.</T>
          </Fact>
        </Facts>
      </div>
    );
  }
  const asks = detail.asks?.filter(isPolicyAsk);
  if (asks === undefined || asks.length === 0) {
    return (
      <div className="flex min-w-0 flex-col gap-2 rounded-sm border border-border bg-background px-2.5 py-2 font-chrome">
        <ApprovalText
          text={prompt || detail.operation}
          label={gt`Docker request`}
          className="font-sans text-muted-foreground"
        />
      </div>
    );
  }
  const [first] = asks;
  const reasons = [...new Set(asks.map((ask) => whyAsked(ask.rule, project, gt)))];
  return (
    <div className="flex min-w-0 flex-col gap-2.5">
      <Headline>
        {asks.length === 1 && first?.rule === "bindMounts" ? (
          <T>
            Mount{" "}
            <Var>
              <code className="font-chrome text-sm">
                <Exact text={first.value} />
              </code>
            </Var>{" "}
            into{" "}
            <Var>
              <Exact text={detail.resource} />
            </Var>
            ?
          </T>
        ) : (
          <T>
            Allow{" "}
            <Var>
              <Exact text={detail.operation} />
            </Var>
            ?
          </T>
        )}
      </Headline>
      <Facts>
        {asks.map((ask, index) => (
          // oxlint-disable-next-line react/no-array-index-key -- asks never reorder and two may read alike
          <Fact key={index} label={factLabel(ask.rule, gt)}>
            <Exact
              text={ask.value}
              className={ask.rule === "bindMounts" ? "font-chrome text-xs" : undefined}
            />
            {ask.resolved !== undefined ? (
              <span className="block text-muted-foreground">
                <T>
                  resolves to{" "}
                  <Var>
                    <Exact text={ask.resolved} className="font-chrome text-xs" />
                  </Var>
                  , the folder Always allows
                </T>
              </span>
            ) : null}
          </Fact>
        ))}
        <Fact label={gt({ context: "Docker approval fact" })`why asked`}>
          {reasons.join(" ")} <ChangeRule thread={thread} />
        </Fact>
      </Facts>
    </div>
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
  const project = useApprovalProjectTitle(thread);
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

  const label = (choice: DockerApprovalAnswer) => {
    if (choice !== "allowProject") return m(ANSWER_LABELS[choice]);
    if (detail.source === "codex") return m(ANSWER_LABELS.allowProjectCodex);
    const asks = detail.asks?.filter(isPolicyAsk) ?? [];
    return asks.length > 0 && project !== null
      ? lastingLabel(asks, project, gt)
      : m(ANSWER_LABELS.allowProject);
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
      <div className="flex min-w-0 flex-wrap items-center gap-2 border-t border-dashed border-warning/40 pt-2.5">
        <span className="me-auto text-xs text-muted-foreground">
          {/* Only a server that lists the stacks a grant shares can say nothing else is. */}
          {isAccess(detail) && detail.asks !== undefined && !detail.asks.some(isStackAsk) ? (
            <T>Nothing else of yours is shared.</T>
          ) : (
            <T>The agent is waiting.</T>
          )}
        </span>
        <div className={className}>
          {answers.map((choice) => (
            <Button
              key={choice}
              size="sm-multiline"
              variant={choice === "allowOnce" || choice === "allowThread" ? "default" : "outline"}
              disabled={responding}
              onClick={() => void send(choice)}
            >
              {label(choice)}
            </Button>
          ))}
        </div>
      </div>
      {error !== null ? (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      ) : null}
    </>
  );
}
