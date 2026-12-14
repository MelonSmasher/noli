import { type EnvironmentId, isAccountForgeKind, type ProjectId } from "@noli/contracts";
import { useGT, useMessages } from "gt-react";

import { accounts } from "../state/accounts";
import { useEnvironmentQuery } from "../state/query";
import { cn } from "../lib/utils";

/**
 * The account a forge write acts as, from the server's binding, shown before the write: in the
 * checkout at `cwd`, else on `project`'s host. Nothing for a host whose writes run on the user's
 * own tools.
 */
export function ForgeActingAccount(props: {
  readonly environmentId: EnvironmentId | null;
  readonly cwd: string | null;
  /** For a write that names its project and host but has no checkout, as a pull request's. */
  readonly project?: { readonly projectId: ProjectId; readonly host: string } | undefined;
  /** The source control provider kind, as git status or the pull request reports it. */
  readonly provider: string | undefined;
  readonly className?: string;
}) {
  const gt = useGT();
  const kind =
    props.provider !== undefined && isAccountForgeKind(props.provider) ? props.provider : null;
  const input =
    kind === null
      ? null
      : props.cwd !== null
        ? { kind, cwd: props.cwd }
        : props.project === undefined
          ? null
          : { kind, projectId: props.project.projectId, host: props.project.host };
  const acting = useEnvironmentQuery(
    input === null || props.environmentId === null
      ? null
      : accounts.forgeActing({ environmentId: props.environmentId, input }),
    useMessages(),
  ).data;
  if (acting === null) return null;
  const host = acting.host;
  const text =
    acting.source === "own"
      ? gt`As this machine's login on ${{ host }}`
      : acting.source === "none"
        ? gt`No account on ${{ host }}`
        : acting.login === undefined
          ? gt`As a Noli account on ${{ host }}`
          : gt`As ${{ login: acting.login }} on ${{ host }}`;
  return (
    <p className={cn("truncate px-2 py-1.5 text-xs text-muted-foreground", props.className)}>
      {text}
    </p>
  );
}
