import * as Schema from "effect/Schema";
import { SourceControlLoginKind } from "@noli/contracts";
import { useAtomValue } from "@effect/atom-react";
import {
  AuthTerminalOperateScope,
  type SourceControlProfile,
  type EnvironmentId,
  type SourceControlProviderDiscoveryItem,
} from "@noli/contracts";
import { useGT, useMessages, msg } from "gt-react";
import { useEnvironmentQuery } from "../../state/query";
import { sourceControlEnvironment } from "../../state/sourceControl";
import { RedactedSensitiveText } from "./RedactedSensitiveText";
import * as Option from "effect/Option";
import { useId, useState } from "react";
import { useEnvironmentScope } from "../../state/session";
import { serverEnvironment } from "../../state/server";
import { SetupTerminal } from "../onboarding/SetupTerminal";
import { Button } from "../ui/button";
import { Input } from "../ui/input";

const isLoginKind = Schema.is(SourceControlLoginKind);
export type ForgeClient = "fj" | "gt";
export function ForgeClientChoice({
  client,
  onChange,
}: {
  client: ForgeClient;
  onChange: (client: ForgeClient) => void;
}) {
  const gt = useGT();
  const name = useId();
  return (
    <fieldset className="mt-4 flex flex-wrap items-center justify-center gap-4 text-sm">
      <legend className="sr-only">{gt`Client`}</legend>
      {(["fj", "gt"] as const).map((value) => (
        <label key={value} className="flex items-center gap-2">
          <input
            name={name}
            type="radio"
            checked={client === value}
            onChange={() => onChange(value)}
          />
          {value === "fj" ? gt`Forgejo · fj` : gt`Gitea · gt`}
        </label>
      ))}
    </fieldset>
  );
}

export function loginCommand(kind: string, client: ForgeClient, host: string) {
  switch (kind) {
    case "cursor-origin":
      return "origin auth login";
    case "azure-devops":
      return "az login";
    case "gitcafe":
      return "cafe auth login --host https://git.cafe/api";
    case "tanstack-source":
      return "src auth login --web";
    case "forgejo": {
      // Only a literal HTTPS URL can be pretyped into a shell. fj does not support subpaths.
      if (
        !/^https:\/\/[a-zA-Z0-9.-]+(?::[0-9]+)?(?:\/[a-zA-Z0-9._-]+)*\/?$/.test(host) ||
        !URL.canParse(host)
      )
        return null;
      if (client === "fj" && new URL(host).pathname !== "/") return null;
      return client === "fj" ? `fj --host ${host} auth add-token` : `gt auth login --host ${host}`;
    }
    default:
      return null;
  }
}

export function ExternalProfile({
  environmentId,
  item: machine,
  inactive,
  client,
  setClient,
  profileId,
  profile,
  onRefresh,
}: {
  environmentId: EnvironmentId;
  item: SourceControlProviderDiscoveryItem;
  client: ForgeClient;
  inactive?: boolean;
  profileId?: string | undefined;
  profile?: SourceControlProfile | undefined;
  setClient: (value: ForgeClient) => void;
  onRefresh: () => void;
}) {
  const gt = useGT();

  const messages = useMessages();
  const probe = useEnvironmentQuery(
    inactive && profileId
      ? sourceControlEnvironment.discovery({ environmentId, input: { profileId } })
      : null,
    messages,
  );
  const result = probe.data?.sourceControlProviders.find((row) => row.kind === machine.kind);
  const scoped = result?.clients?.find((row) => row.executable === client);
  const item = inactive ? { ...machine, ...result, ...scoped } : machine;
  const auth = scoped?.auth ?? result?.auth;
  const account = auth ? Option.getOrNull(auth.account) : null;
  const refresh = inactive ? probe.refresh : onRefresh;
  const [host, setHost] = useState(profile?.host ?? "");
  const [active, start] = useState<string>();
  const config = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const allowed = useEnvironmentScope(environmentId, AuthTerminalOperateScope);
  const organization = host.trim().replace(/\/+$/, "");
  const command = loginCommand(item.kind, client, host.trim());
  if (item.kind !== "forgejo" && !command) return null;
  return (
    <div className="grid gap-3 px-4 py-3">
      {inactive ? (
        <div role="status" className="text-xs text-muted-foreground">
          {probe.isPending ? (
            gt`Checking…`
          ) : !auth || probe.error ? (
            gt`Unavailable`
          ) : item.status === "missing" ? (
            gt`Not installed`
          ) : auth.status === "authenticated" ? (
            account ? (
              <RedactedSensitiveText
                value={account}
                ariaLabel={gt`Toggle source control account visibility`}
                revealTooltip={gt`Click to reveal account`}
                hideTooltip={gt`Click to hide account`}
              />
            ) : (
              messages(msg("Authenticated"))
            )
          ) : auth.status === "unauthenticated" ? (
            messages(msg("Not authenticated"))
          ) : (
            messages(msg("Status unknown"))
          )}
        </div>
      ) : null}
      {active && config ? (
        <SetupTerminal
          session={{
            environmentId,
            agent: item.label,
            cwd: config.cwd,
            keybindings: config.keybindings,
            command: active,
            ...(profileId
              ? { sourceControlProfileId: profileId }
              : config.environment?.capabilities?.sourceControlProfiles && isLoginKind(item.kind)
                ? { sourceControlLoginKind: item.kind }
                : {}),
          }}
          onCommandFinished={refresh}
          onClose={() => {
            start(undefined);
            refresh();
          }}
        />
      ) : (
        <>
          {item.kind === "azure-devops" && item.status === "available" ? (
            item.devopsExtension === false ? (
              <Button
                size="xs"
                disabled={!allowed || !config}
                variant="outline"
                onClick={() => start("az extension add --name azure-devops")}
              >{gt`Install Azure DevOps extension`}</Button>
            ) : item.devopsExtension ? (
              <div className="flex flex-wrap items-end gap-2">
                <label className="grid gap-2 text-sm">
                  {gt`Organization`}
                  <Input
                    value={host}
                    placeholder="https://dev.azure.com/my-org"
                    onChange={(event) => setHost(event.target.value)}
                  />
                </label>
                <Button
                  size="xs"
                  variant="outline"
                  disabled={
                    !allowed ||
                    !config ||
                    !/^https:\/\/dev\.azure\.com\/[a-zA-Z0-9][a-zA-Z0-9-]*$/.test(organization)
                  }
                  onClick={() =>
                    start("az devops configure --defaults organization=" + organization)
                  }
                >{gt`Configure in terminal`}</Button>
              </div>
            ) : null
          ) : null}
          {item.kind === "forgejo" ? (
            <>
              {profile ? null : <ForgeClientChoice client={client} onChange={setClient} />}
              <label className="grid gap-2 text-sm">
                {gt`Server URL`}
                <Input
                  value={host}
                  readOnly={!!profile}
                  placeholder="https://example.com"
                  onChange={(event) => setHost(event.target.value)}
                />
              </label>
              <p className="text-xs text-muted-foreground">{gt`Use HTTPS. For servers under a URL subpath, choose Gitea · gt.`}</p>
            </>
          ) : null}
          <div className="flex flex-wrap items-center gap-3">
            {command ? <code className="break-all text-xs">{command}</code> : null}
            {item.status !== "missing" ? (
              <Button
                size="xs"
                variant="outline"
                disabled={!command || !allowed || !config}
                onClick={() => {
                  if (command) start(command);
                }}
              >{gt`Sign in via terminal`}</Button>
            ) : null}
            <Button size="xs" variant="ghost" onClick={refresh}>{gt`Check again`}</Button>
          </div>
        </>
      )}
    </div>
  );
}
