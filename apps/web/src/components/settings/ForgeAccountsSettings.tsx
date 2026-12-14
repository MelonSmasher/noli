import { useAtomValue } from "@effect/atom-react";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import { settlePromise } from "@noli/client-runtime/state/runtime";
import { sourceControlClients } from "@noli/client-runtime/source-control-clients";
import {
  type AccountForgeKind,
  type AccountId,
  type AccountRecord,
  type AccountRenewer,
  type AccountSignInPrompt,
  type AccountState,
  type EnvironmentId,
  FORGE_DEFAULT_HOSTS,
  forgeDeviceSignInAvailable,
  isAccountForgeKind,
  type ProjectId,
} from "@noli/contracts";
import * as Cause from "effect/Cause";
import * as Redacted from "effect/Redacted";
import { AsyncResult } from "effect/reactivity";
import { msg, T, useGT, Var } from "gt-react";
import { CheckIcon, CopyIcon, ExternalLinkIcon, Trash2Icon } from "lucide-react";
import { useState } from "react";

import { useCopyToClipboard } from "~/hooks/useCopyToClipboard";
import { m } from "~/i18n/messages";
import { sourceControlIcon } from "~/sourceControlPresentation";
import { useClientSettings, useEnvironmentSettings } from "../../hooks/useSettings";
import { ensureLocalApi } from "../../localApi";
import { accounts } from "../../state/accounts";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { formatShortTimestamp } from "../../timestampFormat";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Spinner } from "../ui/spinner";
import { Switch } from "../ui/switch";
import { useRenewedByLabel } from "./AccountSettingsSection";
import { RedactedSensitiveText } from "./RedactedSensitiveText";
import { SettingsSection } from "./settingsLayout";

function DeviceCode(props: { readonly code: string }) {
  return (
    <div className="flex items-center gap-1 font-mono text-lg font-medium">
      <span className="sr-only">{props.code}</span>
      {Array.from(props.code, (char, index) =>
        char === "-" ? (
          <span key={index} aria-hidden className="px-0.5 text-muted-foreground">
            –
          </span>
        ) : (
          <span
            key={index}
            aria-hidden
            className="grid h-10 w-8 place-items-center rounded-md border border-border bg-background shadow-xs"
          >
            {char}
          </span>
        ),
      )}
    </div>
  );
}

type SignInFlow =
  | { readonly status: "starting" }
  | { readonly status: "waiting"; readonly prompt: AccountSignInPrompt }
  | { readonly status: "token"; readonly saving: boolean }
  | { readonly status: "failed"; readonly message: string };

const NO_ACCOUNTS: ReadonlyArray<AccountRecord> = [];
const NO_FLOWS: ReadonlyMap<AccountId, SignInFlow> = new Map();

const forgeIcon = (kind: AccountForgeKind) => {
  const definition = sourceControlClients.find(kind);
  return definition ? sourceControlIcon(definition) : null;
};
const FORGE_ICONS = {
  github: forgeIcon("github"),
  gitlab: forgeIcon("gitlab"),
};

const failureMessage = (cause: Cause.Cause<unknown>) => {
  const error = Cause.squash(cause);
  return error instanceof Error ? (thrownErrorMessage(error, m) ?? error.message) : String(error);
};

const forgeHost = (account: AccountRecord, kind: AccountForgeKind) =>
  account.identity.host ?? FORGE_DEFAULT_HOSTS[kind];

/**
 * Forge accounts whose `gh` or `glab` login the server keeps: each row's host, login and state,
 * which machine renews it, its sign-in, whether it serves its host by default or for the chosen
 * project, and its removal.
 */
export function ForgeAccountsSettings({
  environmentId,
  projectId,
}: {
  readonly environmentId: EnvironmentId;
  /** The project whose own account per host the rows also choose, when Settings shows one. */
  readonly projectId?: ProjectId | undefined;
}) {
  const gt = useGT();
  const view = AsyncResult.getOrElse(
    useAtomValue(accounts.list({ environmentId, input: {} })),
    () => null,
  );
  const accountList = view?.accounts ?? NO_ACCOUNTS;
  const forgeAccounts = accountList.filter((account) => isAccountForgeKind(account.kind));
  const bindings = useEnvironmentSettings(environmentId, (settings) => settings.forgeHostAccounts);
  const projectOverrides = useEnvironmentSettings(environmentId, (settings) =>
    projectId === undefined ? undefined : settings.projectSettingsOverrides[projectId],
  );
  const projectBindings = projectOverrides?.forgeHostAccounts;
  const ownLogin = useEnvironmentSettings(environmentId, (settings) => settings.useOwnForgeLogin);
  const canManage = useAtomValue(accounts.add.permissionAtom(environmentId));
  const canBind = useAtomValue(serverEnvironment.updateSettings.permissionAtom(environmentId));
  const addAccount = useAtomCommand(accounts.add, { label: "add forge account" });
  const removeAccount = useAtomCommand(accounts.remove, { label: "remove forge account" });
  const start = useAtomCommand(accounts.startSignIn, { reportFailure: false });
  const wait = useAtomCommand(accounts.waitForSignIn, { reportFailure: false });
  const cancel = useAtomCommand(accounts.cancelSignIn, { reportFailure: false });
  const signInWithToken = useAtomCommand(accounts.signInWithToken, { reportFailure: false });
  const updateSettings = useAtomCommand(serverEnvironment.updateSettings, {
    label: "save forge account default",
  });
  const [flows, setFlows] = useState(NO_FLOWS);
  const [gitlabHost, setGitlabHost] = useState<string | null>(null);

  const setFlow = (id: AccountId, flow: SignInFlow | null) =>
    setFlows((current) => {
      const next = new Map(current);
      if (flow === null) next.delete(id);
      else next.set(id, flow);
      return next;
    });

  const startDevice = async (id: AccountId) => {
    setFlow(id, { status: "starting" });
    const started = await start({ environmentId, input: { id } });
    if (started._tag !== "Success") {
      setFlow(id, { status: "failed", message: failureMessage(started.cause) });
      return;
    }
    const prompt = started.value;
    setFlow(id, { status: "waiting", prompt });
    const finished = await wait({ environmentId, input: { id } });
    // A newer attempt or a cancel owns the row by now.
    setFlows((current) => {
      const flow = current.get(id);
      if (flow?.status !== "waiting" || flow.prompt !== prompt) return current;
      const next = new Map(current);
      if (finished._tag === "Success") next.delete(id);
      else next.set(id, { status: "failed", message: failureMessage(finished.cause) });
      return next;
    });
  };

  const beginSignIn = (account: AccountRecord, kind: AccountForgeKind) => {
    if (forgeDeviceSignInAvailable(kind, forgeHost(account, kind))) void startDevice(account.id);
    else setFlow(account.id, { status: "token", saving: false });
  };

  const submitToken = async (id: AccountId, token: string) => {
    setFlow(id, { status: "token", saving: true });
    const result = await signInWithToken({
      environmentId,
      input: { id, token: Redacted.make(token) },
    });
    setFlow(
      id,
      result._tag === "Success"
        ? null
        : { status: "failed", message: failureMessage(result.cause) },
    );
  };

  const add = async (kind: AccountForgeKind, host?: string) => {
    const result = await addAccount({
      environmentId,
      input: kind === "github" ? { kind } : { kind, ...(host ? { host } : {}) },
    });
    if (result._tag !== "Success") return;
    setGitlabHost(null);
    beginSignIn(result.value, kind);
  };

  const remove = async (account: AccountRecord, host: string) => {
    const confirmed = await settlePromise(() =>
      ensureLocalApi().dialogs.confirm(
        gt`Remove the ${{ account: account.label }} account? Its sign-in is deleted.`,
        { variant: "destructive" },
      ),
    );
    if (confirmed._tag !== "Success" || !confirmed.value) return;
    setFlow(account.id, null);
    const removed = await removeAccount({ environmentId, input: { id: account.id } });
    if (removed._tag === "Success" && bindings[host] === account.id) {
      void updateSettings({
        environmentId,
        input: { patch: { forgeHostAccounts: { [host]: null } } },
      });
    }
  };

  const setDefault = (account: AccountRecord, host: string, checked: boolean) =>
    void updateSettings({
      environmentId,
      input: { patch: { forgeHostAccounts: { [host]: checked ? account.id : null } } },
    });

  const setProjectAccount = (account: AccountRecord, host: string, checked: boolean) => {
    if (projectId === undefined) return;
    const { forgeHostAccounts: _previous, ...rest } = projectOverrides ?? {};
    const next = { ...projectBindings };
    if (checked) next[host] = account.id;
    else delete next[host];
    const entry = Object.keys(next).length === 0 ? rest : { ...rest, forgeHostAccounts: next };
    void updateSettings({
      environmentId,
      input: {
        patch: {
          projectSettingsOverrides: {
            [projectId]: Object.keys(entry).length === 0 ? null : entry,
          },
        },
      },
    });
  };

  const trimmedGitlabHost = gitlabHost?.trim().toLowerCase() ?? "";

  return (
    <SettingsSection
      title={gt({ context: "forge sign-ins kept by the server" })`Accounts`}
      description={gt`GitHub and GitLab sign-ins this server keeps for its own gh and glab, shared with your other machines. A host with a default account uses it instead of this machine's own login.`}
      headerAction={
        <div className="flex items-center gap-1.5">
          <Button
            size="xs"
            variant="outline"
            disabled={!canManage}
            onClick={() => void add("github")}
          >
            <T>Add GitHub account</T>
          </Button>
          <Button
            size="xs"
            variant="outline"
            disabled={!canManage}
            onClick={() => setGitlabHost(FORGE_DEFAULT_HOSTS.gitlab)}
          >
            <T>Add GitLab account</T>
          </Button>
        </div>
      }
    >
      {canManage ? null : (
        <p className="px-4 py-3 text-sm text-muted-foreground">
          {gt`This connection cannot add accounts.`}
        </p>
      )}
      {gitlabHost !== null ? (
        <form
          className="flex flex-wrap items-center gap-2 px-4 py-3"
          onSubmit={(event) => {
            event.preventDefault();
            if (trimmedGitlabHost.length > 0) void add("gitlab", trimmedGitlabHost);
          }}
        >
          <Input
            autoComplete="off"
            size="sm"
            className="w-56"
            aria-label={gt`GitLab host`}
            placeholder={FORGE_DEFAULT_HOSTS.gitlab}
            value={gitlabHost}
            onChange={(event) => setGitlabHost(event.target.value)}
          />
          <Button size="xs" type="submit" disabled={trimmedGitlabHost.length === 0}>
            <T>Add</T>
          </Button>
          <Button size="xs" variant="ghost" type="button" onClick={() => setGitlabHost(null)}>
            <T>Cancel</T>
          </Button>
          {trimmedGitlabHost.length > 0 && trimmedGitlabHost !== FORGE_DEFAULT_HOSTS.gitlab ? (
            <p className="w-full text-xs text-muted-foreground">
              <T>A self-managed host signs in with a personal access token.</T>
            </p>
          ) : null}
        </form>
      ) : null}
      {forgeAccounts.length === 0 && gitlabHost === null ? (
        <p className="px-4 py-3 text-sm text-muted-foreground">
          {ownLogin ? (
            <T>No accounts. Until you add one, gh and glab use this machine's own login.</T>
          ) : (
            <T>
              No accounts, so gh, glab and GitHub requests here have no login. Add an account, or
              use this machine's own login below.
            </T>
          )}
        </p>
      ) : null}
      {forgeAccounts.map((account) => {
        if (!isAccountForgeKind(account.kind)) return null;
        const kind = account.kind;
        const host = forgeHost(account, kind);
        return (
          <ForgeAccountRow
            key={account.id}
            account={account}
            kind={kind}
            host={host}
            flow={flows.get(account.id)}
            canManage={canManage}
            canBind={canBind}
            isDefault={bindings[host] === account.id}
            projectChoice={
              projectId === undefined ? undefined : projectBindings?.[host] === account.id
            }
            renewer={view?.renewers?.[account.id]}
            onSignIn={() => beginSignIn(account, kind)}
            onUseToken={() => setFlow(account.id, { status: "token", saving: false })}
            onSubmitToken={(token) => void submitToken(account.id, token)}
            onCancel={() => {
              setFlow(account.id, null);
              void cancel({ environmentId, input: { id: account.id } });
            }}
            onSetDefault={(checked) => setDefault(account, host, checked)}
            onSetProject={(checked) => setProjectAccount(account, host, checked)}
            onRemove={() => void remove(account, host)}
          />
        );
      })}
      <div className="flex items-start justify-between gap-4 border-t border-border px-4 py-3">
        <div className="grid gap-0.5">
          <p className="text-sm font-medium">
            <T>Use this machine's own gh and glab login</T>
          </p>
          <p className="text-xs text-muted-foreground">
            <T>
              For hosts with no default account: the gh and glab logins and token variables already
              on this machine. Off, those hosts have no login. Not shared with your other machines.
            </T>
          </p>
        </div>
        <Switch
          checked={ownLogin}
          disabled={!canBind}
          aria-label={gt`Use this machine's own gh and glab login`}
          onCheckedChange={(checked) =>
            void updateSettings({
              environmentId,
              input: { patch: { useOwnForgeLogin: Boolean(checked) } },
            })
          }
        />
      </div>
    </SettingsSection>
  );
}

function ForgeAccountRow({
  account,
  kind,
  host,
  flow,
  canManage,
  canBind,
  isDefault,
  projectChoice,
  renewer,
  onSignIn,
  onUseToken,
  onSubmitToken,
  onCancel,
  onSetDefault,
  onSetProject,
  onRemove,
}: {
  readonly account: AccountRecord;
  readonly kind: AccountForgeKind;
  readonly host: string;
  readonly flow: SignInFlow | undefined;
  readonly canManage: boolean;
  readonly canBind: boolean;
  readonly isDefault: boolean;
  /** Whether the chosen project uses this account for its host; absent without a project. */
  readonly projectChoice: boolean | undefined;
  readonly renewer: AccountRenewer | undefined;
  readonly onSignIn: () => void;
  readonly onUseToken: () => void;
  readonly onSubmitToken: (token: string) => void;
  readonly onCancel: () => void;
  readonly onSetDefault: (checked: boolean) => void;
  readonly onSetProject: (checked: boolean) => void;
  readonly onRemove: () => void;
}) {
  const gt = useGT();
  const [token, setToken] = useState("");
  const timestampFormat = useClientSettings((settings) => settings.timestampFormat);
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    timeout: 1500,
    target: {
      target: "sign-in code",
      unavailableMessage: msg("Clipboard API is unavailable while copying sign-in code."),
      failureMessage: msg("Failed to copy sign-in code to the clipboard."),
    },
  });
  const Icon = FORGE_ICONS[kind];
  const stateLabels: Record<AccountState, string> = {
    ready: gt({ context: "account state" })`Ready`,
    needs_sign_in: gt({ context: "account state" })`Needs sign-in`,
    disabled: gt({ context: "account state" })`Disabled`,
    withdrawn: gt({ context: "account state" })`Withdrawn`,
  };
  const deviceAvailable = forgeDeviceSignInAvailable(kind, host);
  const busy = flow?.status === "starting" || flow?.status === "waiting";
  const signedIn = account.state === "ready";
  const renewedBy = useRenewedByLabel(renewer);

  return (
    <div className="grid gap-2 border-t border-border px-4 py-3 first:border-t-0">
      <div className="flex flex-wrap items-center gap-3">
        {Icon ? <Icon className="size-4 shrink-0 text-muted-foreground" /> : null}
        <div className="min-w-0 flex-1">
          <div className="truncate text-sm text-foreground">
            {account.identity.login ? (
              <RedactedSensitiveText
                value={account.identity.login}
                ariaLabel={gt`Toggle forge account visibility`}
                revealTooltip={gt`Click to reveal account`}
                hideTooltip={gt`Click to hide account`}
              />
            ) : (
              <T>Not signed in</T>
            )}
          </div>
          <p className="truncate text-xs text-muted-foreground">
            {[
              host,
              stateLabels[account.state],
              account.scope === "this_machine" ? gt`This machine only` : null,
              renewedBy,
            ]
              .filter(Boolean)
              .join(" · ")}
          </p>
        </div>
        <label className="flex items-center gap-2 text-xs text-muted-foreground">
          <Switch
            checked={isDefault}
            disabled={!canBind}
            onCheckedChange={onSetDefault}
            aria-label={gt`Default account for ${{ host }}`}
          />
          <T>Default</T>
        </label>
        {projectChoice === undefined ? null : (
          <label className="flex items-center gap-2 text-xs text-muted-foreground">
            <Switch
              checked={projectChoice}
              disabled={!canBind}
              onCheckedChange={onSetProject}
              aria-label={gt`This project's account for ${{ host }}`}
            />
            <T>This project</T>
          </label>
        )}
        {busy ? null : (
          <div className="flex items-center gap-1">
            <Button size="xs" variant="outline" disabled={!canManage} onClick={onSignIn}>
              {deviceAvailable
                ? signedIn
                  ? gt`Sign in again`
                  : gt`Sign in`
                : signedIn
                  ? gt`Replace token`
                  : gt`Add token`}
            </Button>
            {deviceAvailable ? (
              <Button size="xs" variant="ghost" disabled={!canManage} onClick={onUseToken}>
                <T>Use a token</T>
              </Button>
            ) : null}
          </div>
        )}
        <Button
          size="icon-xs"
          variant="ghost-destructive"
          disabled={!canManage}
          aria-label={gt`Remove account`}
          onClick={onRemove}
        >
          <Trash2Icon />
        </Button>
      </div>

      {account.state === "needs_sign_in" && account.stateDetail ? (
        <p className="text-xs text-destructive">{account.stateDetail}</p>
      ) : null}

      {flow?.status === "starting" ? (
        <p className="flex items-center gap-2 text-xs text-muted-foreground">
          <Spinner />
          <T>Starting the sign-in…</T>
        </p>
      ) : null}

      {flow?.status === "waiting" ? (
        <div className="grid gap-3 rounded-lg border border-border bg-muted/40 p-3 sm:grid-cols-[auto_1fr] sm:items-center">
          <div className="flex items-center gap-2">
            <DeviceCode code={flow.prompt.userCode} />
            <Button
              size="icon-xs"
              variant="ghost"
              aria-label={gt`Copy code`}
              onClick={() => copyToClipboard(flow.prompt.userCode, undefined)}
            >
              {isCopied ? <CheckIcon className="size-3.5" /> : <CopyIcon className="size-3.5" />}
            </Button>
          </div>
          <div className="grid gap-2 sm:justify-items-end">
            <div className="flex items-center gap-1.5">
              <Button
                size="sm"
                render={
                  <a href={flow.prompt.verificationUri} target="_blank" rel="noreferrer noopener" />
                }
                onClick={() => copyToClipboard(flow.prompt.userCode, undefined)}
              >
                <T>Copy code & open the sign-in page</T>
                <ExternalLinkIcon aria-hidden className="size-3.5" />
              </Button>
              <Button size="sm" variant="ghost" onClick={onCancel}>
                <T>Cancel</T>
              </Button>
            </div>
            <p className="flex items-center gap-1.5 text-xs text-muted-foreground">
              <span aria-hidden className="size-1.5 rounded-full bg-warning" />
              <T>
                Waiting for approval · code expires at{" "}
                <Var>
                  {formatShortTimestamp(
                    new Date(flow.prompt.expiresAt).toISOString(),
                    timestampFormat,
                  )}
                </Var>
              </T>
            </p>
          </div>
        </div>
      ) : null}

      {flow?.status === "token" ? (
        <form
          className="flex flex-wrap items-center gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            const value = token.trim();
            if (value.length === 0) return;
            setToken("");
            onSubmitToken(value);
          }}
        >
          <Input
            type="password"
            autoComplete="off"
            size="sm"
            className="min-w-0 flex-1"
            aria-label={gt`Personal access token for ${{ host }}`}
            placeholder={gt`Personal access token`}
            value={token}
            disabled={flow.saving}
            onChange={(event) => setToken(event.target.value)}
          />
          <Button size="xs" type="submit" disabled={flow.saving || token.trim().length === 0}>
            {flow.saving ? <Spinner /> : null}
            <T>Save token</T>
          </Button>
          <Button size="xs" variant="ghost" type="button" onClick={onCancel}>
            <T>Cancel</T>
          </Button>
        </form>
      ) : null}

      {flow?.status === "failed" ? (
        <p role="alert" className="text-xs text-destructive">
          {flow.message}
        </p>
      ) : null}
    </div>
  );
}
