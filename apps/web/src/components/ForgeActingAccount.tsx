import {
  type EnvironmentId,
  isAccountForgeKind,
  isSourceControlProfileKind,
  type ProjectId,
} from "@noli/contracts";
import { useGT, useMessages } from "gt-react";

import { accounts } from "../state/accounts";
import { useEnvironmentQuery } from "../state/query";
import { cn } from "../lib/utils";

/**
 * The provider identity for an API write. Git may use SSH or a separate credential helper.
 */
export function ForgeActingAccount(props: {
  readonly environmentId: EnvironmentId | null;
  readonly cwd: string | null;
  /** For a write that names its project and host but has no checkout, as a pull request's. */
  readonly project?: { readonly projectId: ProjectId; readonly host: string } | undefined;
  /** The source control provider kind, as git status or the pull request reports it. */
  readonly provider: string | undefined;
  readonly supportsProfiles?: boolean;
  readonly className?: string;
}) {
  const gt = useGT();
  const kind = props.provider;
  const input =
    props.project &&
    (isAccountForgeKind(kind) || (props.supportsProfiles && isSourceControlProfileKind(kind)))
      ? { kind, ...props.project }
      : props.cwd !== null && isAccountForgeKind(kind)
        ? { kind, cwd: props.cwd }
        : null;
  const acting = useEnvironmentQuery(
    input === null || props.environmentId === null
      ? null
      : accounts.forgeActing({ environmentId: props.environmentId, input }),
    useMessages(),
  ).data;
  if (acting === null) return null;
  const host = acting.host;
  const text =
    acting.profileLabel !== undefined
      ? gt`Using profile ${{ label: acting.profileLabel }} on ${{ host }}`
      : acting.apiCredential === "saved"
        ? gt`Using a saved token on ${{ host }}`
        : acting.apiCredential === "blocked"
          ? gt`Access blocked on ${{ host }}`
          : acting.source === "own"
            ? gt`As this machine's login on ${{ host }}`
            : acting.source === "none"
              ? gt`No account on ${{ host }}`
              : acting.login === undefined
                ? gt`As a Noli account on ${{ host }}`
                : gt`As ${{ login: acting.login }} on ${{ host }}`;
  return (
    <p className={cn("truncate px-2 py-1.5 text-xs text-muted-foreground", props.className)}>
      {props.cwd ? gt`Provider API · ${{ text }}` : text}
    </p>
  );
}
