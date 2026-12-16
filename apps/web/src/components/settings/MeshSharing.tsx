import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentId, FleetDomain, FleetView } from "@noli/contracts";
import { AsyncResult } from "effect/reactivity";
import { useGT, useLocale } from "gt-react";
import { useId, useState } from "react";

import { fleet } from "~/mesh/fleet";
import { meshStatusAtomFor } from "~/mesh/state";
import { useAtomCommand } from "~/state/use-atom-command";
import { Switch } from "../ui/switch";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import {
  fleetDomainsWaiting,
  fleetPeerSharing,
  fleetShareCommand,
  fleetSharesEverything,
} from "./MeshSharing.logic";

interface Requested {
  /** The view the switch was flipped against; a newer view carries the server's answer. */
  readonly view: FleetView;
  readonly granted: boolean;
  readonly pending: boolean;
}

/**
 * One switch per fleet domain this machine shares with a paired machine, in one row. What each
 * shares is in its tooltip, so the list of machines stays short.
 */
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
  const locale = useLocale();
  const id = useId();
  const canManage = useAtomValue(fleet.setGrant.permissionAtom(environmentId));
  const setGrant = useAtomCommand(fleet.setGrant, { reportFailure: false });
  const [requested, setRequested] = useState<Partial<Record<FleetDomain, Requested>>>({});
  const [failed, setFailed] = useState(false);
  const meshStatus = AsyncResult.getOrElse(
    useAtomValue(meshStatusAtomFor(environmentId)),
    () => null,
  );
  const thisMachine = meshStatus?.name;
  const peerName = view.status.peers.find((peer) => peer.transport === transport)?.name;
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

  // A switch flipped against this view shows its new state until the next view answers.
  const domains = sharing.domains.map((entry) => {
    const request = requested[entry.domain];
    return request?.view === view ? { ...entry, granted: request.granted } : entry;
  });
  const waitingDomains = fleetDomainsWaiting(domains);
  const waiting = waitingDomains.flatMap((domain) => describe(domain)?.label ?? []);
  const everything = fleetSharesEverything(domains);

  return (
    <div className="mt-1.5 space-y-1">
      <p className="font-medium text-foreground">{gt`Share accounts and settings`}</p>
      <div className="flex flex-wrap gap-x-4 gap-y-1.5">
        {domains.map(({ domain, granted }) => {
          const copy = describe(domain);
          if (copy === null) return null;
          const request = requested[domain];
          return (
            <Tooltip key={domain}>
              <TooltipTrigger
                delay={200}
                render={<label className="flex items-center gap-1.5 text-foreground" />}
              >
                <Switch
                  size="sm"
                  aria-label={copy.label}
                  aria-describedby={`${id}-${domain}`}
                  checked={granted}
                  disabled={!sharing.canChange || request?.pending === true}
                  onCheckedChange={(checked) => void change(domain, Boolean(checked))}
                />
                {copy.label}
              </TooltipTrigger>
              <span id={`${id}-${domain}`} className="sr-only">
                {copy.description}
              </span>
              <TooltipPopup side="bottom" className="max-w-72">
                {copy.description}
              </TooltipPopup>
            </Tooltip>
          );
        })}
      </div>
      {everything ? <p>{gt`Sharing everything both ways.`}</p> : null}
      {waiting.length === 0 ? null : (
        <p>
          {gt`Waiting for that machine to turn on ${{ domains: new Intl.ListFormat(locale, { type: "conjunction" }).format(waiting) }} too.`}
        </p>
      )}
      {waiting.length === 0 ||
      thisMachine === undefined ||
      !meshStatus?.instanceId ||
      peerName === undefined ? null : (
        <p>
          {gt`Fix: on ${{ machine: peerName }}, turn on ${{ domains: new Intl.ListFormat(locale, { type: "conjunction" }).format(waiting) }} for ${{ thisMachine }} in Settings → Environments, or run:`}{" "}
          <code className="mt-1 block w-fit select-all font-mono text-foreground">
            {fleetShareCommand(meshStatus.instanceId, waitingDomains)}
          </code>
        </p>
      )}
      {sharing.canChange ? null : <p>{gt`This device cannot change what is shared.`}</p>}
      {failed ? (
        <p role="alert" className="text-destructive">
          {gt`Sharing did not change. Try again.`}
        </p>
      ) : null}
    </div>
  );
}
