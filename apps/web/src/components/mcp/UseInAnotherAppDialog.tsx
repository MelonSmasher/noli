import {
  AuthAccessWriteScope,
  AuthMcpClientAccess,
  type EnvironmentId,
  mcpClientScopes,
  sessionGrantsScope,
} from "@noli/contracts";
import { managedRuntimeModeDenial } from "@noli/client-runtime/contract-labels";
import { CheckIcon, CopyIcon } from "lucide-react";
import * as Result from "effect/Result";
import { T, useGT, useMessages, Var } from "gt-react";
import { useState } from "react";

import { isLoopbackHostname } from "~/environments/primary/target";
import { namedClipboardTarget, useCopyToClipboard } from "~/hooks/useCopyToClipboard";
import { useNowSecond } from "~/hooks/useNowSecond";
import { useEnvironmentHttpBaseUrl } from "~/state/environments";
import { useManagedPolicy } from "~/state/managedPolicy";
import { mintMcpApprovalCodeOn } from "~/state/peerPairingCode";
import { useEnvironmentScope, useEnvironmentSessionState } from "~/state/session";
import { AccessOption, accessConfig } from "../auth/ConnectAgentSurface";
import { useAccessEnvironment } from "../settings/useAccessEnvironment";
import { Button } from "../ui/button";
import { Dialog } from "../ui/dialog";
import { RadioGroup } from "../ui/radio-group";
import { WizardFooter, WizardHeader, WizardPanel, WizardPopup } from "../ui/wizard";
import { closeUseInAnotherApp } from "./useInAnotherAppDialogStore";

export function UseInAnotherAppDialog({ requested }: { readonly requested: EnvironmentId | null }) {
  const { environment, label } = useAccessEnvironment(requested);
  const environmentId = environment?.environmentId ?? null;
  const baseUrl = useEnvironmentHttpBaseUrl(environmentId);
  const url = baseUrl === null ? null : new URL("/mcp", baseUrl);
  const gt = useGT();
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) closeUseInAnotherApp();
      }}
    >
      <WizardPopup>
        <WizardHeader title={gt`Use Noli in another app (MCP)`} />
        <WizardPanel>
          {environmentId !== null && url !== null && isLoopbackHostname(url.hostname) ? (
            <LocalMcpSetup
              key={environmentId}
              environmentId={environmentId}
              name={label ?? gt`this computer`}
              url={url.href}
            />
          ) : (
            <p className="text-sm text-muted-foreground">
              <T>Connect to a local environment first.</T>
            </p>
          )}
        </WizardPanel>
        <WizardFooter>
          <Button onClick={closeUseInAnotherApp}>
            <T>Done</T>
          </Button>
        </WizardFooter>
      </WizardPopup>
    </Dialog>
  );
}

function LocalMcpSetup({
  environmentId,
  name,
  url,
}: {
  readonly environmentId: EnvironmentId;
  readonly name: string;
  readonly url: string;
}) {
  const gt = useGT();
  const messages = useMessages();
  const session = useEnvironmentSessionState(environmentId).data;
  const canMint = useEnvironmentScope(environmentId, AuthAccessWriteScope);
  const policy = useManagedPolicy(environmentId);
  const [picked, setPicked] = useState<AuthMcpClientAccess>("read-only");
  const disabledReason = (level: AuthMcpClientAccess) =>
    !canMint ||
    session === null ||
    !mcpClientScopes(level).every((scope) => sessionGrantsScope(session, scope))
      ? gt`This device cannot grant this on ${{ environment: name }}.`
      : level === "read-only"
        ? undefined
        : managedRuntimeModeDenial(policy, level, messages);
  const allowed = disabledReason(picked) === undefined;
  return (
    <section className="space-y-4">
      <p className="text-sm">
        <T>
          Add the URL in an MCP client running on this computer. Choose Streamable HTTP with OAuth.
          Use the approval code when the client opens the sign-in page.
        </T>
      </p>
      <CopyRow label={gt`URL`} value={url} />
      <RadioGroup
        aria-label={gt`What can the app do?`}
        value={picked}
        onValueChange={(value) => setPicked(value as AuthMcpClientAccess)}
      >
        {AuthMcpClientAccess.literals.map((level) => (
          <AccessOption
            key={level}
            access={level}
            selected={level === picked}
            disabledReason={disabledReason(level)}
          />
        ))}
      </RadioGroup>
      {allowed ? (
        <ApprovalCode key={picked} environmentId={environmentId} name={name} access={picked} />
      ) : null}
    </section>
  );
}

/** "Get code" mints on click; the code is never copied or sent anywhere by itself. */
function ApprovalCode({
  environmentId,
  name,
  access,
}: {
  readonly environmentId: EnvironmentId;
  readonly name: string;
  readonly access: AuthMcpClientAccess;
}) {
  const [code, setCode] = useState<{
    readonly credential: string;
    readonly expiresAt: number;
  } | null>(null);
  const gt = useGT();
  const m = useMessages();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const now = useNowSecond();
  const live = code !== null && now < code.expiresAt;
  const mint = async () => {
    setPending(true);
    setError(null);
    const result = await mintMcpApprovalCodeOn(environmentId, access);
    setPending(false);
    if (Result.isSuccess(result)) {
      setCode({
        credential: result.success.credential,
        expiresAt: result.success.expiresAt.epochMilliseconds,
      });
    } else {
      setError(gt`Could not get a code from ${{ environment: name }}. Try again.`);
    }
  };
  const left = code === null ? 0 : Math.max(0, Math.floor((code.expiresAt - now) / 1000));
  return (
    <div className="space-y-1.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-sm">
          <T>
            Code to approve{" "}
            <span className="font-medium">
              <Var>{m(accessConfig[access].label)}</Var>
            </span>
          </T>
        </span>
        {live ? null : (
          <Button size="sm" variant="outline" disabled={pending} onClick={() => void mint()}>
            {pending ? gt`Getting code…` : code === null ? gt`Get code` : gt`New code`}
          </Button>
        )}
      </div>
      {code !== null ? (
        live ? (
          <>
            <CopyRow label={gt({ context: "approval code" })`Code`} value={code.credential} />
            <p className="text-xs text-muted-foreground">
              {gt`Expires ${{ time: `${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}` }} · one use`}
            </p>
          </>
        ) : (
          <p className="text-xs text-muted-foreground">
            <T>The code expired.</T>
          </p>
        )
      ) : null}
      {error ? <p className="text-xs text-destructive-foreground">{error}</p> : null}
    </div>
  );
}

function CopyRow({ label, value }: { readonly label: string; readonly value: string }) {
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    timeout: 1500,
    target: namedClipboardTarget(label),
  });
  const gt = useGT();
  return (
    <div className="flex min-w-0 items-center gap-2 rounded-lg border border-border bg-muted/50 px-3 py-2">
      <span className="shrink-0 text-xs text-muted-foreground">{label}</span>
      <span className="min-w-0 flex-1 truncate font-mono text-sm">{value}</span>
      <Button
        size="icon-xs"
        variant="ghost"
        aria-label={gt`Copy ${{ label }}`}
        onClick={() => copyToClipboard(value, undefined)}
      >
        {isCopied ? <CheckIcon className="size-3.5" /> : <CopyIcon className="size-3.5" />}
      </Button>
    </div>
  );
}
