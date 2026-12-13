import { useAtomValue } from "@effect/atom-react";
import { thrownErrorMessage } from "@noli/client-runtime/errors";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@noli/client-runtime/state/runtime";
import {
  type AccountRecord,
  AccountsRpcError,
  accountDriverKind,
  AuthProvidersManageScope,
  type EnvironmentId,
  isMachineLocalAccountEndpoint,
} from "@noli/contracts";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import { msg, part, plural, T, useGT, Var } from "gt-react";
import { useState } from "react";

import { m as resolveMessage } from "~/i18n/messages";
import { accounts } from "../../state/accounts";
import { readEnvironmentScope } from "../../state/session";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Label } from "../ui/label";
import { Spinner } from "../ui/spinner";
import { SettingsRow } from "./settingsLayout";

/** The harness whose accounts are custom model endpoints rather than sign-ins. */
export const ENDPOINT_ACCOUNT_DRIVER = accountDriverKind("opencode-api-key")!;

export const ENDPOINT_ACCOUNT_WIZARD_STEPS = [
  msg({ context: "wizard step" })`Provider`,
  msg({ context: "wizard step" })`Endpoint`,
] as const;

export const ENDPOINT_ACCOUNT_FORM_ID = "add-provider-endpoint-form";

// The server's check, so a bad URL is explained here instead of failing to encode.
const isEndpointBaseUrl = (value: string): boolean => {
  if (!URL.canParse(value)) return false;
  const url = new URL(value);
  return (
    (url.protocol === "http:" || url.protocol === "https:") &&
    url.username === "" &&
    url.password === "" &&
    url.search === "" &&
    url.hash === ""
  );
};

const isAccountsRpcError = Schema.is(AccountsRpcError);

function useEndpointAccountErrorText() {
  const gt = useGT();
  return (error: unknown): string => {
    if (isAccountsRpcError(error)) {
      switch (error.reason) {
        case "endpoint":
          return error.detail ?? gt`Couldn't list the endpoint's models.`;
        case "fleet_outdated":
          return gt`A paired machine needs updating before this account can be shared.`;
        case "machine_local":
          return gt`This endpoint is on a private network, so its account stays on this machine.`;
      }
    }
    return (
      (error instanceof Error ? thrownErrorMessage(error, resolveMessage) : null) ??
      gt`Couldn't list the endpoint's models.`
    );
  };
}

export interface EndpointAccountDraft {
  readonly open: boolean;
  readonly setOpen: (open: boolean) => void;
  readonly baseUrl: string;
  readonly apiKey: string;
  readonly saving: boolean;
  readonly error: string | null;
  readonly canAdd: boolean;
  /** The added account, or null when it was not added; the reason is in `error`. */
  readonly add: () => Promise<AccountRecord | null>;
  readonly setBaseUrl: (value: string) => void;
  readonly setApiKey: (value: string) => void;
}

/** The add dialog's endpoint form: base URL and key, added as one account once its models list. */
export function useEndpointAccountDraft(environmentId: EnvironmentId): EndpointAccountDraft {
  const gt = useGT();
  const errorText = useEndpointAccountErrorText();
  const addAccount = useAtomCommand(accounts.add, { reportFailure: false });
  const [open, setOpen] = useState(false);
  const [baseUrl, setBaseUrl] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const canAdd = !saving && baseUrl.trim() !== "" && apiKey.trim() !== "";

  const add = async (): Promise<AccountRecord | null> => {
    if (!canAdd || !readEnvironmentScope(environmentId, AuthProvidersManageScope)) return null;
    const url = baseUrl.trim();
    if (!isEndpointBaseUrl(url)) {
      setError(gt`Enter an http or https URL, such as https://api.example.com/v1.`);
      return null;
    }
    setSaving(true);
    setError(null);
    const result = await addAccount({
      environmentId,
      input: { kind: "opencode-api-key", apiKey: Redacted.make(apiKey.trim()), baseUrl: url },
    });
    setSaving(false);
    if (result._tag === "Failure") {
      if (!isAtomCommandInterrupted(result)) setError(errorText(squashAtomCommandFailure(result)));
      return null;
    }
    return result.value;
  };

  return {
    open,
    setOpen,
    baseUrl,
    apiKey,
    saving,
    error,
    canAdd,
    add,
    setBaseUrl: (value: string) => {
      setBaseUrl(value);
      setError(null);
    },
    setApiKey: (value: string) => {
      setApiKey(value);
      setError(null);
    },
  };
}

/** Shown while the draft is open; the dialog's footer button submits it. */
export function EndpointAccountFields({
  draft,
  environmentLabel,
  onSubmit,
}: {
  readonly draft: EndpointAccountDraft;
  readonly environmentLabel: string;
  readonly onSubmit: () => void;
}) {
  return (
    <form
      id={ENDPOINT_ACCOUNT_FORM_ID}
      className="grid gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        onSubmit();
      }}
    >
      <p className="text-sm text-muted-foreground">
        <T>
          Any OpenAI-compatible endpoint. Noli lists its models when you add it and keeps the key in
          the vault on <Var>{environmentLabel}</Var>.
        </T>
      </p>
      <fieldset disabled={draft.saving} className="contents">
        <div className="grid gap-1.5">
          <Label htmlFor="endpoint-account-url">
            <T>Base URL</T>
          </Label>
          <Input
            id="endpoint-account-url"
            placeholder="http://localhost:11434/v1"
            value={draft.baseUrl}
            onChange={(event) => draft.setBaseUrl(event.target.value)}
            spellCheck={false}
            maxLength={2_048}
            autoFocus
          />
        </div>
        <div className="grid gap-1.5">
          <Label htmlFor="endpoint-account-key">
            <T>API key</T>
          </Label>
          <Input
            id="endpoint-account-key"
            type="password"
            autoComplete="off"
            maxLength={4_096}
            value={draft.apiKey}
            onChange={(event) => draft.setApiKey(event.target.value)}
          />
        </div>
        {draft.error ? (
          <p role="alert" className="text-sm text-destructive">
            {draft.error}
          </p>
        ) : null}
      </fieldset>
    </form>
  );
}

/** An endpoint account's host and listed models, with a refresh that asks the endpoint again. */
export function EndpointAccountSection({
  environmentId,
  account,
  readOnly,
}: {
  readonly environmentId: EnvironmentId;
  readonly account: AccountRecord;
  readonly readOnly: boolean;
}) {
  const gt = useGT();
  const errorText = useEndpointAccountErrorText();
  const canManage = useAtomValue(accounts.update.permissionAtom(environmentId)) && !readOnly;
  const update = useAtomCommand(accounts.update, { reportFailure: false });
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const endpoint = account.endpoint;
  if (endpoint === undefined) return null;
  const host = new URL(endpoint.baseUrl).host;
  const count = endpoint.models.length;

  const refresh = async () => {
    if (refreshing) return;
    setRefreshing(true);
    setError(null);
    const result = await update({ environmentId, input: { id: account.id, refreshModels: true } });
    setRefreshing(false);
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      setError(errorText(squashAtomCommandFailure(result)));
    }
  };

  return (
    <SettingsRow
      title={gt`Endpoint`}
      description={[
        gt`${plural(
          { count },
          {
            one: part`${{ host }}, ${{ count }} model`,
            other: part`${{ host }}, ${{ count }} models`,
          },
        )}`,
        isMachineLocalAccountEndpoint(endpoint)
          ? gt`This endpoint is on a private network, so its account stays on this machine.`
          : null,
      ]
        .filter(Boolean)
        .join(" · ")}
      status={
        error ? (
          <span role="alert" className="text-destructive">
            {error}
          </span>
        ) : undefined
      }
      control={
        <Button
          size="xs"
          variant="outline"
          disabled={!canManage || refreshing}
          aria-busy={refreshing}
          onClick={() => void refresh()}
        >
          {refreshing ? <Spinner /> : null}
          <T>Refresh models</T>
        </Button>
      }
    />
  );
}
