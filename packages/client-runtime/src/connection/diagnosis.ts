import { mSource, msg, type M } from "gt-i18n";
import { errorI18nMessage, resolveMarkedText } from "../errors/translatable.ts";
import type { ConnectionHop, SupervisorConnectionState } from "./model.ts";
import { presentConnectionState } from "./presentation.ts";

export type ConnectionHopResult = "ok" | "failed" | "unchecked";

export interface ConnectionDiagnosisHop {
  readonly hop: ConnectionHop;
  readonly label: string;
  readonly result: ConnectionHopResult;
}

export interface ConnectionDiagnosis {
  readonly headline: string;
  readonly retryAttempt: number | null;
  readonly hops: ReadonlyArray<ConnectionDiagnosisHop>;
  readonly steps: ReadonlyArray<string>;
  readonly facts: ReadonlyArray<readonly [label: string, value: string]>;
}

export interface ConnectionDiagnosisInput {
  readonly hostLabel: string;
  readonly state: SupervisorConnectionState;
  readonly clientVersion?: string | undefined;
  readonly serverVersion?: string | null | undefined;
}

export function presentConnectionDiagnosis(
  input: ConnectionDiagnosisInput,
  resolve: M = mSource,
): ConnectionDiagnosis | null {
  const failure = input.state.lastFailure;
  const offline = input.state.phase === "offline";
  if (failure === null && !offline) return null;
  const hop = offline ? "device" : (failure?.hop ?? "server");
  const facts = [];
  if (input.clientVersion)
    facts.push([resolve(msg("Client version")), input.clientVersion] as const);
  if (input.serverVersion)
    facts.push([resolve(msg("Server version")), input.serverVersion] as const);
  if (failure?.httpStatus !== undefined) facts.push(["HTTP", String(failure.httpStatus)] as const);
  if (failure?.traceId) facts.push([resolve(msg("Trace ID")), failure.traceId] as const);
  const text = failure && errorI18nMessage(failure);
  const sessionRejected =
    failure?.failureCause === "session_expired" || failure?.failureCause === "session_revoked";
  return {
    headline: offline
      ? resolve(msg("This device is offline."))
      : sessionRejected
        ? resolve(
            msg`${{ host: input.hostLabel }} no longer accepts this device. Pair it again in Settings › Environments.`,
          )
        : text === undefined || text === null
          ? failure!.detail
          : resolveMarkedText(text, resolve),
    retryAttempt:
      presentConnectionState(input.state).phase === "reconnecting" ? input.state.attempt : null,
    hops: [
      {
        hop: "device",
        label: resolve(msg("This device")),
        result: hop === "device" ? "failed" : "ok",
      },
      { hop: "server", label: input.hostLabel, result: hop === "server" ? "failed" : "unchecked" },
    ],
    steps: [
      offline
        ? resolve(msg("Check this device's network connection."))
        : resolve(msg("Check that the local server is running.")),
    ],
    facts,
  };
}

const HOP_MARK = { ok: "ok", failed: "FAILED", unchecked: "not checked" } as const;

/** One plain-text block for bug reports. */
export function connectionDiagnosisText(hostLabel: string, diagnosis: ConnectionDiagnosis): string {
  return [
    `Noli connection to ${hostLabel}: ${diagnosis.headline}`,
    "",
    ...diagnosis.hops.map((hop) => `${hop.label}: ${HOP_MARK[hop.result]}`),
    "",
    ...diagnosis.facts.map(([label, value]) => `${label}: ${value}`),
  ].join("\n");
}
