import { useAtomValue } from "@effect/atom-react";
import {
  type EnvironmentId,
  type ServerSettings,
  type ServerSettingsPatch,
  type SourceControlProviderDiscoveryItem,
  SourceControlProfileKind,
  FORGEJO_MACHINE_LOGIN,
  forgejoDefaultKey,
} from "@noli/contracts";
import * as Schema from "effect/Schema";
import { useGT } from "gt-react";
import { useState } from "react";
import { randomUUID } from "../../lib/utils";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import {
  ExternalProfile,
  ForgeClientChoice,
  loginCommand,
  type ForgeClient,
} from "./ExternalProfile";

const supported = Schema.is(SourceControlProfileKind);

export function ManagedSourceProfiles({
  environmentId,
  login,
  item,
  profiles,
  active,
  bindings,
  client,
  project,
  assignment,
  overridden,
  onRefresh,
  onCheckProfile,
}: {
  environmentId: EnvironmentId;
  login: React.ReactNode;
  item: SourceControlProviderDiscoveryItem;
  profiles: ServerSettings["sourceControlProfiles"];
  active: string | undefined;
  bindings: ServerSettings["sourceControlProfileIds"];
  client: ForgeClient;
  project: boolean;
  assignment: string;
  overridden: boolean;
  onRefresh: () => void;
  onCheckProfile: (id: string) => void;
}) {
  const gt = useGT();
  const canEdit = useAtomValue(serverEnvironment.updateSettings.permissionAtom(environmentId));
  const save = useAtomCommand(serverEnvironment.updateSettings, {
    label: "save source control profile",
  });
  const [editing, edit] = useState<string>();
  const [removing, remove] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [tool, setTool] = useState(client);
  const [cliLogin, setCliLogin] = useState(false);
  const [emailInput, setEmailInput] = useState("");
  const [url, setUrl] = useState("");
  const kind = item.kind;
  if (!supported(kind)) return null;
  const rows = Object.entries(profiles).filter(([, p]) => p.kind === kind);
  const previous = editing ? profiles[editing] : undefined;
  const choice = kind === "gitcafe" || kind === "tanstack-source";
  const tokenBased = kind === "bitbucket" || (choice && !cliLogin);
  const machinePin = project && kind === "forgejo" && active === FORGEJO_MACHINE_LOGIN;
  const hostDefaults =
    kind === "forgejo" ? Object.keys(bindings).filter((key) => key.startsWith("forgejo@")) : [];
  const missingAssignments = (project || kind !== "forgejo" ? [assignment] : hostDefaults).filter(
    (key) => {
      const id = bindings[key];
      return id && id !== FORGEJO_MACHINE_LOGIN && profiles[id]?.kind !== kind;
    },
  );
  const offerMachine = project && kind === "forgejo" && (machinePin || hostDefaults.length > 0);
  if (project && !rows.length && !overridden && !offerMachine) return null;
  const update = async (patch: ServerSettingsPatch, nextEditor?: string) => {
    if (busy || !canEdit || (project && patch.sourceControlProfiles)) return;
    setBusy(true);
    const result = await save({ environmentId, input: { patch } });
    setBusy(false);
    if (result._tag === "Success") {
      edit(nextEditor);
      remove(undefined);
      // Project pins and labels are already reflected in settings. Forgejo sign-ins
      // use their own per-server probe, independent of the machine discovery result.
      if (project || kind === "forgejo") return;
      const next = patch.sourceControlProfileIds?.[assignment];
      if (next === null) onRefresh();
      else if (next) onCheckProfile(next);
      else if (
        active &&
        patch.sourceControlProfiles?.[active]?.token !== profiles[active]?.token &&
        patch.sourceControlProfiles?.[active]?.token
      )
        onCheckProfile(active);
    }
  };
  const defaultKey = (id: string) => {
    const host = profiles[id]?.host;
    return kind === "forgejo" && host && URL.canParse(host)
      ? forgejoDefaultKey(new URL(host).host)
      : kind;
  };
  const isDefault = (id: string) => bindings[defaultKey(id)] === id;
  const changeDefault = (id: string) => ({
    sourceControlProfileIds: {
      [defaultKey(id)]: isDefault(id) ? null : id,
    },
  });
  const select = (id: string | null) => ({ sourceControlProfileIds: { [assignment]: id } });
  const begin = (id: string) => {
    edit(id);
    remove(undefined);
    setCliLogin(!!profiles[id]?.cliLogin);
    setTool(profiles[id]?.forgeClient ?? client);
    setEmailInput(profiles[id]?.email ?? "");
    setUrl(profiles[id]?.host ?? "");
  };
  return (
    <section className="grid gap-2 px-1 sm:px-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-chrome text-xs">{gt`Profiles`}</h3>
        {!project && !editing ? (
          <Button
            size="xs"
            variant="outline"
            disabled={!canEdit || busy}
            onClick={() => begin("new")}
          >{gt`Add profile`}</Button>
        ) : null}
      </div>
      <p className="text-xs text-muted-foreground">
        {kind === "cursor-origin"
          ? gt`Profiles apply to Noli and Git over HTTPS. Shell commands use your machine login.`
          : gt`Profiles apply to Noli’s source control actions. Git and shell commands use your machine login.`}
      </p>
      {offerMachine && !overridden ? (
        <p className="text-xs text-muted-foreground">
          {gt`If your SSH remote uses a different host name or port, pin the matching profile for this project.`}
        </p>
      ) : null}
      {offerMachine ? (
        <div className="flex flex-wrap items-center justify-between gap-2 text-sm">
          <span>{gt`This machine`}</span>
          <Button
            size="xs"
            variant="outline"
            disabled={busy || !canEdit}
            onClick={() => void update(select(machinePin ? null : FORGEJO_MACHINE_LOGIN))}
          >
            {machinePin ? gt`Clear override` : gt`Use machine credentials`}
          </Button>
        </div>
      ) : null}
      {missingAssignments.map((key) => (
        <div key={key} className="flex flex-wrap items-center justify-between gap-2 text-sm">
          <span className="min-w-40 flex-1 break-words">
            {key.startsWith("forgejo@") ? key.slice("forgejo@".length) + " · " : null}
            {gt`Account unavailable. This assignment blocks other logins until you replace or clear it.`}
          </span>
          <Button
            disabled={busy || !canEdit}
            size="xs"
            variant="outline"
            onClick={() => void update({ sourceControlProfileIds: { [key]: null } })}
          >
            {project ? gt`Clear override` : gt`Clear default`}
          </Button>
        </div>
      ))}
      {rows.map(([id, p]) => (
        <div key={id} className="flex flex-wrap items-center gap-2 border-t border-border py-2">
          <div className="min-w-32 flex-1 break-words text-sm">
            {p.label}
            <div className="break-all font-chrome text-xs text-muted-foreground">
              {[
                p.forgeClient ??
                  (p.kind === "bitbucket" || choice
                    ? p.cliLogin
                      ? item.executable
                      : gt`Token`
                    : item.executable),

                p.host,
                isDefault(id) ? (kind === "forgejo" ? gt`Host default` : gt`Default`) : null,
                overridden && id === active ? gt`Project override` : null,
                gt`This machine only`,
              ]
                .filter(Boolean)
                .join(" · ")}
            </div>
          </div>
          {project ? (
            <Button
              disabled={busy || !canEdit}
              size="xs"
              variant="outline"
              onClick={() => void update(select(overridden && active === id ? null : id))}
            >
              {overridden && active === id ? gt`Clear override` : gt`Pin for this project`}
            </Button>
          ) : removing === id ? (
            <div className="flex w-full flex-wrap items-center gap-2 text-xs">
              <span>{gt`Remove this profile and its saved credentials?`}</span>
              {Object.values(bindings).includes(id)
                ? gt`Assigned hosts and projects will stay blocked on this machine until you clear or replace the assignment.`
                : null}
              <Button
                size="xs"
                variant="destructive-outline"
                disabled={busy}
                onClick={() =>
                  void update({
                    sourceControlProfiles: { [id]: null },
                  })
                }
              >
                {gt`Remove`}
              </Button>
              <Button
                size="xs"
                variant="ghost"
                onClick={() => remove(undefined)}
              >{gt`Cancel`}</Button>
            </div>
          ) : (
            <>
              {!isDefault(id) || kind === "forgejo" ? (
                <Button
                  size="xs"
                  variant="outline"
                  disabled={!canEdit || busy}
                  onClick={() => void update(changeDefault(id))}
                >
                  {isDefault(id) ? gt`Use machine credentials` : gt`Use profile`}
                </Button>
              ) : null}
              <Button
                size="xs"
                variant="ghost"
                disabled={!canEdit || busy}
                onClick={() => begin(id)}
              >{gt`Manage`}</Button>
            </>
          )}
        </div>
      ))}
      {!project && editing && (editing === "new" || previous) ? (
        <form
          key={editing}
          className="grid gap-3 border-t border-border py-3 text-sm"
          onSubmit={(event) => {
            event.preventDefault();
            const data = new FormData(event.currentTarget);
            const label = String(data.get("label") ?? "").trim();
            const email = String(data.get("email") ?? "").trim();
            const token = String(data.get("token") ?? "").trim();
            if (!label || (!previous && tokenBased && !token)) return;
            const id = editing === "new" ? randomUUID() : editing;
            void update(
              {
                sourceControlProfiles: {
                  [id]: {
                    kind,
                    label,
                    ...(cliLogin ? { cliLogin: true as const } : {}),
                    ...(kind === "forgejo" ? { forgeClient: tool, host: url.trim() } : {}),
                    ...(email ? { email } : {}),
                    ...(tokenBased ? { token: token || previous?.token || "" } : {}),
                  },
                },
                ...(!previous && tokenBased ? select(id) : {}),
              },
              !previous && !tokenBased ? id : undefined,
            );
          }}
        >
          <label className="grid gap-1">
            {gt`Profile name`}
            <Input
              required
              autoComplete="off"
              maxLength={120}
              name="label"
              defaultValue={previous?.label ?? ""}
            />
          </label>
          {kind === "forgejo" && !previous ? (
            <>
              <ForgeClientChoice client={tool} onChange={setTool} />
              <label className="grid gap-1">
                {gt`Server URL`}
                <Input
                  required
                  value={url}
                  placeholder="https://example.com"
                  onChange={(e) => setUrl(e.target.value)}
                />
              </label>
              <p className="text-xs">{gt`Use HTTPS. For servers under a URL subpath, choose Gitea · gt.`}</p>
            </>
          ) : null}
          {choice && !previous ? (
            <div className="flex flex-wrap gap-4">
              <label className="flex items-center gap-2">
                <input
                  type="radio"
                  name="method"
                  checked={!cliLogin}
                  onChange={() => setCliLogin(false)}
                />
                {gt`Token`}
              </label>
              <label className="flex items-center gap-2">
                <input
                  type="radio"
                  name="method"
                  checked={cliLogin}
                  onChange={() => setCliLogin(true)}
                />
                {gt`Sign in via terminal`}
              </label>
            </div>
          ) : null}
          {kind === "bitbucket" ? (
            <label className="grid gap-1">
              {gt`Atlassian email for API tokens only`}
              <Input
                name="email"
                type="email"
                maxLength={320}
                value={emailInput}
                onChange={(event) => setEmailInput(event.target.value)}
              />
            </label>
          ) : null}
          {tokenBased ? (
            <label className="grid gap-1">
              {previous ? gt`Replace token` : gt`Token`}
              <Input
                name="token"
                type="password"
                autoComplete="new-password"
                maxLength={16384}
                required={!previous?.token || (previous.email ?? "") !== emailInput.trim()}
              />
            </label>
          ) : null}
          {!previous ? (
            <p className="text-xs text-muted-foreground">
              {tokenBased
                ? gt`This profile becomes the default on this machine.`
                : gt`Save this profile, sign in, then choose Use profile to make it the default.`}
            </p>
          ) : null}
          <div className="flex flex-wrap gap-2">
            <Button
              type="submit"
              disabled={
                busy || !canEdit || (kind === "forgejo" && !loginCommand(kind, tool, url.trim()))
              }
              size="xs"
            >
              {previous || !tokenBased ? gt`Save` : gt`Save and use`}
            </Button>
            <Button
              size="xs"
              type="button"
              variant="ghost"
              onClick={() => edit(undefined)}
            >{gt`Cancel`}</Button>
            {previous ? (
              <Button
                className="ms-auto"
                size="xs"
                type="button"
                disabled={busy}
                variant="ghost-destructive"
                onClick={() => {
                  remove(editing);
                  edit(undefined);
                }}
              >{gt`Remove`}</Button>
            ) : null}
          </div>
        </form>
      ) : null}
      {!project &&
      editing &&
      previous &&
      editing !== active &&
      kind !== "bitbucket" &&
      (!choice || previous.cliLogin) ? (
        <ExternalProfile
          key={"login:" + editing}
          environmentId={environmentId}
          item={{ ...item, ...item.clients?.find((c) => c.executable === previous.forgeClient) }}
          inactive
          profileId={editing}
          profile={previous}
          client={previous.forgeClient ?? client}
          setClient={setTool}
          onRefresh={onRefresh}
        />
      ) : null}
      {!editing || editing === active ? login : null}
      {active && profiles[active] && kind !== "forgejo" && !project && !editing ? (
        <Button
          variant="ghost"
          size="xs"
          disabled={busy || !canEdit}
          onClick={() => void update(select(null))}
        >{gt`Use machine credentials`}</Button>
      ) : null}
    </section>
  );
}
