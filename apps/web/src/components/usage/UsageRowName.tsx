import type { ProviderDriverKind } from "@noli/contracts";
import { formatModelSlugName } from "@noli/shared/model";
import type { ReactNode } from "react";

import { modelMakerIcon } from "../chat/modelMakerIcon";
import { ProviderInstanceIcon } from "../chat/ProviderInstanceIcon";
import { ProviderPackageIcon } from "../chat/ProviderPackageIcon";
import { modelLogoDriver } from "./usageProviders";

/** What a usage row is about: its icon, its name, and a quieter word on where or whose it is. */
export function UsageRowName({
  icon,
  label,
  detail,
}: {
  /** The slot stays when a row has none, so names line up down the column. */
  readonly icon: ReactNode;
  readonly label: ReactNode;
  readonly detail?: string | null | undefined;
}) {
  return (
    <span className="flex min-w-0 items-center gap-2.5">
      <span className="inline-flex size-3.5 shrink-0 items-center justify-center">{icon}</span>
      {/* Side by side where there is room; in a narrow container the detail goes under the name. */}
      <span className="flex min-w-0 items-baseline gap-x-2.5 @max-lg:flex-col @max-lg:items-stretch">
        <span className="min-w-0 truncate">{label}</span>
        {detail ? (
          <span className="min-w-0 shrink-2 truncate text-xs text-muted-foreground">{detail}</span>
        ) : null}
      </span>
    </span>
  );
}

/** A model by its logo and its name, never its raw id. `driver` is the harness it ran on. */
export function UsageModelName({
  model,
  driver = modelLogoDriver(model),
  label = formatModelSlugName(model),
  detail,
}: {
  readonly model: string;
  readonly driver?: ProviderDriverKind | null | undefined;
  readonly label?: string | undefined;
  readonly detail?: string | null | undefined;
}) {
  const makerIcon = modelMakerIcon(model);
  return (
    <UsageRowName
      icon={
        makerIcon ? (
          <ProviderPackageIcon icon={makerIcon} className="size-3.5 shrink-0" aria-hidden />
        ) : driver === null ? null : (
          <ProviderInstanceIcon driverKind={driver} displayName={label} iconClassName="size-3.5" />
        )
      }
      label={label}
      detail={detail}
    />
  );
}
