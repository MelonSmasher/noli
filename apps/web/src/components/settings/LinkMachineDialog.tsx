import { type LinkableMachine, rankMachinesByHint } from "@noli/client-runtime/link-request";
import type { AuthMcpClientAccess, EnvironmentId } from "@noli/contracts";
import { T, useGT, Var } from "gt-react";
import { type ReactNode, useId, useRef, useState } from "react";

import { useLinkableMachines } from "~/state/peerLinks";
import { EnvironmentMachineIcon } from "../EnvironmentMachineIcon";
import { Button } from "../ui/button";
import { Dialog } from "../ui/dialog";
import { Radio, RadioGroup } from "../ui/radio-group";
import { WizardFooter, WizardHeader, WizardPanel, WizardPopup } from "../ui/wizard";
import { LinkAccessPicker } from "./LinkAccessPicker";

/** What the user chose: a machine to link at an access level, or one already linked as it is. */
export type LinkMachineChoice =
  | {
      readonly type: "link";
      readonly machine: LinkableMachine;
      readonly access: AuthMcpClientAccess;
    }
  | { readonly type: "use-existing"; readonly machine: LinkableMachine };

/**
 * Picks a paired server to link `environmentId` to, and what its agents may do there. Linking
 * goes over Noli Mesh, so there is no address or code to enter. `submit` settles to an error to
 * show, or null once linked; the dialog then closes.
 */
export function LinkMachineDialog(props: {
  readonly environmentId: EnvironmentId;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  /** Words from the agent's request that preselect a machine. */
  readonly hint?: string;
  readonly initialMachine?: (machines: ReadonlyArray<LinkableMachine>) => EnvironmentId | null;
  readonly initialAccess: AuthMcpClientAccess;
  /** A machine already linked may be answered with as it is; Settings never relinks one. */
  readonly offerExisting: boolean;
  /** The only machines to offer, in place of the user's paired servers. */
  readonly machines?: ReadonlyArray<LinkableMachine>;
  /** Shown above the access choice. */
  readonly note?: ReactNode;
  readonly submit: (choice: LinkMachineChoice) => Promise<string | null>;
}) {
  const gt = useGT();
  const formId = useId();
  const listed = useLinkableMachines(
    props.environmentId,
    props.open && props.machines === undefined,
  );
  const machines = props.machines ?? rankMachinesByHint(listed.machines, props.hint);
  // Null until the user picks; until then the request's best match is picked.
  const [choice, setChoice] = useState<EnvironmentId | null>(null);
  const [access, setAccess] = useState<AuthMcpClientAccess>(props.initialAccess);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Enter then a click can both run before a re-render; this guard is synchronous.
  const inFlight = useRef(false);
  const selectedId = choice ?? props.initialMachine?.(machines) ?? null;
  const selected = machines.find((machine) => machine.environmentId === selectedId);
  const useExisting = selected?.linked === true;
  const ready = selected !== undefined && (!useExisting || props.offerExisting);

  // Every close resets, so a reopened dialog never shows the last answer.
  const close = () => {
    props.onOpenChange(false);
    setChoice(null);
    setAccess(props.initialAccess);
    setError(null);
  };

  const submit = async () => {
    if (inFlight.current || selected === undefined || !ready) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    const failure = await props.submit(
      useExisting
        ? { type: "use-existing", machine: selected }
        : { type: "link", machine: selected, access },
    );
    inFlight.current = false;
    setBusy(false);
    if (failure === null) close();
    else setError(failure);
  };

  return (
    <Dialog
      open={props.open}
      onOpenChange={(next) => {
        // An answer that lands after a close would still link, and would close a reopened dialog.
        if (!next && busy) return;
        if (next) props.onOpenChange(true);
        else close();
      }}
    >
      <WizardPopup>
        <WizardHeader
          title={gt`Link a machine`}
          description={gt`Agents here can then launch, message and wait on threads there, over Noli Mesh. Revoke it in that machine's Sharing & access, or by removing its Mesh pairing.`}
        />
        <WizardPanel holdHeight={busy}>
          <form
            id={formId}
            className="space-y-4"
            autoComplete="off"
            onSubmit={(event) => {
              event.preventDefault();
              void submit();
            }}
          >
            {machines.length === 0 ? (
              <p className="text-sm text-muted-foreground">
                {listed.loading ? (
                  <T>Loading machines…</T>
                ) : (
                  <T>
                    No paired machine to link. Pair one with full control in Settings › Connections
                    › Noli Mesh, then link it here.
                  </T>
                )}
              </p>
            ) : (
              <MachinePicker
                machines={machines}
                value={selectedId}
                disabled={busy}
                offerExisting={props.offerExisting}
                onChange={(next) => {
                  setChoice(next);
                  setError(null);
                }}
              />
            )}
            {props.note}
            {selected === undefined ? null : useExisting ? (
              <p className="text-xs text-muted-foreground">
                <T>
                  This environment is already linked to <Var>{selected.label}</Var>. The agent can
                  use that link as it is.
                </T>
              </p>
            ) : (
              <LinkAccessPicker value={access} onChange={setAccess} disabled={busy} />
            )}
            {error !== null ? (
              <p role="alert" className="text-xs text-destructive">
                {error}
              </p>
            ) : null}
          </form>
        </WizardPanel>
        <WizardFooter>
          <Button variant="outline" type="button" disabled={busy} onClick={close}>
            <T>Cancel</T>
          </Button>
          <Button form={formId} type="submit" disabled={busy || !ready}>
            {busy
              ? gt`Linking…`
              : useExisting
                ? gt`Use this link`
                : gt({ context: "verb, button that links two machines" })`Link`}
          </Button>
        </WizardFooter>
      </WizardPopup>
    </Dialog>
  );
}

/** The user's paired servers, the best match for the request first. */
function MachinePicker(props: {
  readonly machines: ReadonlyArray<LinkableMachine>;
  readonly value: EnvironmentId | null;
  readonly disabled: boolean;
  readonly offerExisting: boolean;
  readonly onChange: (value: EnvironmentId) => void;
}) {
  const gt = useGT();
  const labelId = useId();
  return (
    <div className="space-y-2">
      <span id={labelId} className="block text-xs font-medium">
        {gt({ context: "label for a list of machines to choose from" })`Machine`}
      </span>
      <RadioGroup
        aria-labelledby={labelId}
        value={props.value}
        disabled={props.disabled}
        onValueChange={(next) => props.onChange(next as EnvironmentId)}
      >
        {props.machines.map((machine) => {
          const unavailable = machine.linked && !props.offerExisting;
          return (
            <label
              key={machine.environmentId}
              className="flex cursor-pointer items-center gap-2.5 rounded-lg border px-3 py-2 text-sm has-disabled:cursor-default has-disabled:opacity-64"
            >
              <Radio value={machine.environmentId} disabled={unavailable} />
              <EnvironmentMachineIcon
                kind={machine.machine}
                className="size-4 shrink-0 text-muted-foreground"
              />
              <span className="min-w-0 flex-1 truncate font-medium">{machine.label}</span>
              {machine.linked ? (
                <span className="shrink-0 text-xs text-muted-foreground">
                  <T>Linked</T>
                </span>
              ) : !machine.connected ? (
                <span className="shrink-0 text-xs text-muted-foreground">
                  <T>Offline</T>
                </span>
              ) : null}
            </label>
          );
        })}
      </RadioGroup>
    </div>
  );
}
