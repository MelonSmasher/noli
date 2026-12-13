import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentId, FleetDomain, FleetView } from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { useGT } from "gt-react";
import { useState } from "react";

import { fleet } from "~/mesh/fleet";
import { useAtomCommand } from "~/state/use-atom-command";
import { Switch } from "../ui/switch";
import { fleetPeerSharing } from "./MeshSharing.logic";

interface Requested {
  /** The view the switch was flipped against; a newer view carries the server's answer. */
  readonly view: FleetView;
  readonly granted: boolean;
  readonly pending: boolean;
}

/** One switch per fleet domain this machine shares with a paired machine. */
export function MeshSharing({
  environmentId,
  view,
  transport,
}: {
  readonly environmentId: EnvironmentId;
  readonly view: FleetView;
  readonly transport: string;
}) {
  const gt = useGT();
  const canManage = useAtomValue(fleet.setGrant.permissionAtom(environmentId));
  const setGrant = useAtomCommand(fleet.setGrant, { reportFailure: false });
  const [requested, setRequested] = useState<Partial<Record<FleetDomain, Requested>>>({});
  const [failed, setFailed] = useState(false);
  const sharing = fleetPeerSharing(view, transport, canManage);
  if (sharing === null) return null;

  const change = async (domain: FleetDomain, granted: boolean) => {
    setFailed(false);
    setRequested((current) => ({ ...current, [domain]: { view, granted, pending: true } }));
    const result = await setGrant({ environmentId, input: { transport, domain, granted } });
    const failure = AsyncResult.isFailure(result);
    setRequested((current) => {
      const entry = current[domain];
      if (!failure && entry !== undefined) {
        return { ...current, [domain]: { ...entry, pending: false } };
      }
      const next = { ...current };
      delete next[domain];
      return next;
    });
    if (failure) setFailed(true);
  };

  const describe = (domain: FleetDomain) => {
    switch (domain) {
      case "fleet.policy":
        return {
          label: gt({ context: "fleet sharing switch" })`Settings`,
          description: gt`Settings you share across machines.`,
        };
      case "fleet.accounts":
        return {
          label: gt({ context: "fleet sharing switch" })`Accounts`,
          description: gt`The provider accounts you added, without their sign-ins.`,
        };
      case "fleet.secrets":
        return {
          label: gt({ context: "fleet sharing switch" })`Sign-ins`,
          description: gt`Claude, Codex, Antigravity, GitHub and GitLab sign-ins, sealed so only the machines you share them with can read them. One machine renews each sign-in and the others follow it.`,
        };
      case "fleet.usage":
        return {
          label: gt({ context: "fleet sharing switch" })`Usage`,
          description: gt`Tokens and costs of each turn, without prompts or replies.`,
        };
      default:
        return null;
    }
  };

  return (
    <div className="mt-1.5 space-y-1">
      <p className="font-medium text-foreground">{gt`Share accounts and settings`}</p>
      {sharing.domains.map(({ domain, granted }) => {
        const copy = describe(domain);
        if (copy === null) return null;
        const request = requested[domain];
        const shown = request?.view === view ? request : undefined;
        return (
          <label key={domain} className="flex items-center gap-2">
            <Switch
              size="sm"
              checked={shown?.granted ?? granted}
              disabled={sharing.blocked !== null || request?.pending === true}
              onCheckedChange={(checked) => void change(domain, Boolean(checked))}
            />
            <span className="min-w-0">
              <span className="text-foreground">{copy.label}</span>
              {" · "}
              {copy.description}
            </span>
          </label>
        );
      })}
      {sharing.blocked === "not_allowed" ? (
        <p>{gt`To share with it, pair again and choose "Full control and sharing" on that machine.`}</p>
      ) : sharing.blocked === "not_in_fleet" ? (
        <p>{gt`You can change these once it syncs with this machine's fleet.`}</p>
      ) : sharing.blocked === "no_access" ? (
        <p>{gt`This device cannot change what is shared.`}</p>
      ) : null}
      {failed ? (
        <p role="alert" className="text-destructive">
          {gt`Sharing did not change. Try again.`}
        </p>
      ) : null}
    </div>
  );
}
