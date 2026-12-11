import { useAtomValue } from "@effect/atom-react";
import {
  type EnvironmentId,
  PROVIDER_DISPLAY_NAMES,
  type ProviderDriverKind,
  type ProviderInstanceId,
} from "@t3tools/contracts";
import { Atom } from "effect/reactivity";

import { resolveProviderInstanceDisplayName } from "@t3tools/client-runtime/state/provider-instance-display";
import { serverEnvironment } from "~/state/server";
import { ProviderInstanceIcon } from "./ProviderInstanceIcon";

// Keyed per instance so provider status pushes don't rerender the live row.
const providerStartingPresentationAtom = Atom.family((key: string) =>
  Atom.make((get): string | null => {
    const [environmentId, instanceId] = key.split("\u0000") as [string, string];
    const config = get(serverEnvironment.configValueAtom(environmentId as EnvironmentId));
    const provider = config?.providers.find((candidate) => candidate.instanceId === instanceId);
    return provider ? resolveProviderInstanceDisplayName(provider) : null;
  }).pipe(Atom.withLabel("provider-starting-presentation")),
);

/** The logo of the provider a run is waiting on, shown in place of the thinking icon. */
export function ProviderStartingIcon(props: {
  readonly environmentId: EnvironmentId | null;
  readonly instanceId: ProviderInstanceId;
  readonly driver: ProviderDriverKind;
}) {
  const presentation = useAtomValue(
    providerStartingPresentationAtom(`${props.environmentId ?? ""}\u0000${props.instanceId}`),
  );
  return (
    <ProviderInstanceIcon
      driverKind={props.driver}
      displayName={presentation ?? PROVIDER_DISPLAY_NAMES[props.driver] ?? ""}
      className="z-auto"
      iconClassName="size-4"
    />
  );
}
